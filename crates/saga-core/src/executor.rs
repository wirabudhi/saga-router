//! Executors: the HTTP boundary (docs/01 §6).
//!
//! One trait, [`Executor`], with a single implementation that covers every
//! provider M1 supports. Upstream has ~40 subclasses because each vendor needs
//! its own auth dance; M1's scope is "API key + one HTTP POST", which is a
//! configuration difference (URL, headers, dialect) rather than a behavioural
//! one — so it lives in [`RequestSpec`], not in a subclass.
//!
//! The streaming contract is the important part: [`Executor::execute`] returns
//! a [`UpstreamResponse`] whose body is a `Stream<Item = Result<Bytes>>`. Nothing
//! in this module buffers the body (docs/07 §3 rule 2), and the stream is
//! forwarded to the client as-is after per-event translation.

use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures::stream::Stream;
use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, CONTENT_TYPE};
use reqwest::Client;
use serde_json::Value;

use crate::catalog::ProviderFormat;
use crate::error::CoreError;
use crate::wire::anthropic::ANTHROPIC_VERSION;

/// Byte stream of an upstream response body.
pub type ByteStream = Box<dyn Stream<Item = Result<Bytes, CoreError>> + Send + Unpin>;

/// Everything needed to issue one upstream call.
#[derive(Debug, Clone)]
pub struct RequestSpec {
    pub url: String,
    /// Credential to send. `None` means the provider takes no auth.
    pub api_key: Option<String>,
    /// Wire dialect the body is encoded in.
    pub format: ProviderFormat,
    /// Provider-specific static headers from the registry (e.g. `anthropic-version`).
    pub extra_headers: Vec<(String, String)>,
    /// Ask the upstream to stream.
    pub stream: bool,
}

impl RequestSpec {
    pub fn new(url: impl Into<String>, format: ProviderFormat) -> Self {
        RequestSpec {
            url: url.into(),
            api_key: None,
            format,
            extra_headers: Vec::new(),
            stream: false,
        }
    }

    pub fn with_api_key(mut self, key: Option<String>) -> Self {
        self.api_key = key.filter(|k| !k.trim().is_empty());
        self
    }

    pub fn with_stream(mut self, stream: bool) -> Self {
        self.stream = stream;
        self
    }

    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.extra_headers.push((name.into(), value.into()));
        self
    }

    /// Build the header map for this request.
    ///
    /// Auth shape differs by dialect: Anthropic authenticates with `x-api-key`,
    /// OpenAI-compatible gateways with `Authorization: Bearer`.
    pub fn headers(&self) -> Result<HeaderMap, CoreError> {
        let mut headers = HeaderMap::new();
        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

        if let Some(key) = &self.api_key {
            let value = HeaderValue::from_str(key)
                .map_err(|_| CoreError::InvalidRequest("API key is not a valid header value".into()))?;
            match self.format {
                ProviderFormat::Claude => {
                    headers.insert(HeaderName::from_static("x-api-key"), value);
                }
                _ => {
                    let bearer = HeaderValue::from_str(&format!("Bearer {key}"))
                        .map_err(|_| CoreError::InvalidRequest("API key is not a valid header value".into()))?;
                    headers.insert(reqwest::header::AUTHORIZATION, bearer);
                }
            }
        }

        if self.stream {
            headers.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        }

        if self.format == ProviderFormat::Claude
            && !self.extra_headers.iter().any(|(n, _)| n.eq_ignore_ascii_case("anthropic-version"))
        {
            headers.insert(
                HeaderName::from_static("anthropic-version"),
                HeaderValue::from_static(ANTHROPIC_VERSION),
            );
        }

        for (name, value) in &self.extra_headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| CoreError::InvalidRequest(format!("bad header name: {name}")))?;
            let value = HeaderValue::from_str(value)
                .map_err(|_| CoreError::InvalidRequest(format!("bad header value for {name}")))?;
            headers.insert(name, value);
        }

        Ok(headers)
    }
}

/// An upstream response, already de-chunked into a byte stream.
pub struct UpstreamResponse {
    pub status: u16,
    pub headers: HeaderMap,
    /// `None` for non-streaming calls (the body was consumed as JSON).
    pub body: Option<ByteStream>,
    /// Non-streaming body, parsed.
    pub json: Option<Value>,
    /// Non-streaming body, raw (for error reporting when JSON parsing failed).
    pub raw_body: Option<String>,
    pub url: String,
}

impl std::fmt::Debug for UpstreamResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("UpstreamResponse")
            .field("status", &self.status)
            .field("url", &self.url)
            .field("streaming", &self.body.is_some())
            .field("json", &self.json)
            .finish()
    }
}

impl UpstreamResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Convert a non-2xx response into a [`CoreError`] carrying upstream text.
    pub fn into_error(self) -> CoreError {
        let message = self
            .json
            .as_ref()
            .and_then(extract_upstream_message)
            .or_else(|| self.raw_body.as_ref().map(|b| truncate(b, 2_000)))
            .unwrap_or_else(|| format!("upstream returned HTTP {}", self.status));
        CoreError::upstream(self.status, message, self.raw_body)
    }
}

/// True when the response is an SSE stream.
///
/// Some gateways omit or mangle `Content-Type`, so a missing header is treated
/// as "assume SSE" — the caller only reaches this check when it asked to
/// stream, and re-reading a JSON body as SSE yields nothing rather than
/// corrupting output.
pub fn is_event_stream(headers: &HeaderMap) -> bool {
    match headers.get(CONTENT_TYPE).and_then(|v| v.to_str().ok()) {
        Some(value) => {
            let value = value.to_ascii_lowercase();
            value.contains("text/event-stream") || !value.contains("json")
        }
        None => true,
    }
}

/// Pull a human-readable message out of either error dialect.
pub fn extract_upstream_message(body: &Value) -> Option<String> {
    // OpenAI: {"error": {"message": "..."}} — Anthropic: same, plus {"type":"error"}
    if let Some(msg) = body
        .get("error")
        .and_then(|e| e.get("message"))
        .and_then(Value::as_str)
    {
        return Some(msg.to_string());
    }
    // Some gateways return {"message": "..."} at the top level.
    body.get("message")
        .and_then(Value::as_str)
        .map(str::to_string)
}

fn truncate(s: &str, max: usize) -> String {
    if s.len() <= max {
        return s.to_string();
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &s[..end])
}

/// Provider call boundary.
#[async_trait]
pub trait Executor: Send + Sync {
    /// Provider id this executor serves (for logs/metrics).
    fn provider(&self) -> &str;

    /// Issue the request. Streaming requests return an open byte stream;
    /// non-streaming requests return a parsed JSON body.
    async fn execute(
        &self,
        spec: &RequestSpec,
        body: Value,
    ) -> Result<UpstreamResponse, CoreError>;
}

/// Shared `reqwest` client + the single implementation of [`Executor`].
///
/// One client per process is the design (docs/07 §3 rule 6): HTTP/2
/// keep-alive to providers is reused across requests instead of a TLS
/// handshake per call. The client is cheap to clone (`Arc` inside).
#[derive(Debug, Clone)]
pub struct HttpExecutor {
    provider: String,
    client: Client,
    timeout: Duration,
}

/// Connect timeout default (upstream `FETCH_CONNECT_TIMEOUT_MS`, 60 s).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(60);
/// Whole-request timeout for non-streaming calls. Streams are unbounded.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(600);

impl HttpExecutor {
    pub fn new(provider: impl Into<String>) -> Result<Self, CoreError> {
        let client = Client::builder()
            .connect_timeout(DEFAULT_CONNECT_TIMEOUT)
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(16)
            .build()
            .map_err(|e| CoreError::Transport(format!("http client build failed: {e}")))?;
        Ok(HttpExecutor {
            provider: provider.into(),
            client,
            timeout: DEFAULT_REQUEST_TIMEOUT,
        })
    }

    /// Reuse an existing client (the server holds one for the whole process).
    pub fn with_client(provider: impl Into<String>, client: Client) -> Self {
        HttpExecutor {
            provider: provider.into(),
            client,
            timeout: DEFAULT_REQUEST_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn client(&self) -> &Client {
        &self.client
    }
}

#[async_trait]
impl Executor for HttpExecutor {
    fn provider(&self) -> &str {
        &self.provider
    }

    async fn execute(
        &self,
        spec: &RequestSpec,
        body: Value,
    ) -> Result<UpstreamResponse, CoreError> {
        let headers = spec.headers()?;
        let mut request = self
            .client
            .post(&spec.url)
            .headers(headers)
            .json(&body);

        if !spec.stream {
            request = request.timeout(self.timeout);
        }

        let response = request.send().await.map_err(|e| {
            if e.is_timeout() {
                CoreError::Transport(format!("upstream timeout after {:?}", self.timeout))
            } else if e.is_connect() {
                CoreError::Transport(format!("cannot connect to {}: {e}", spec.url))
            } else {
                CoreError::Transport(e.to_string())
            }
        })?;

        let status = response.status().as_u16();
        let headers = response.headers().clone();
        let url = response.url().to_string();

        if spec.stream && is_event_stream(&headers) {
            // Do not buffer: hand the raw byte stream to the caller. Error
            // statuses are still streamed so the caller can read the body and
            // build an error frame in the right dialect.
            let stream: ByteStream = Box::new(
                response
                    .bytes_stream()
                    .map(|item| item.map_err(|e| CoreError::Transport(e.to_string()))),
            );
            let stream = if (200..300).contains(&status)
                && crate::quirks::codebuddy::variant(&self.provider)
                    == Some(crate::quirks::codebuddy::Variant::Cn)
            {
                crate::quirks::codebuddy::normalize_cn_stream(stream)
            } else {
                stream
            };
            return Ok(UpstreamResponse {
                status,
                headers,
                body: Some(stream),
                json: None,
                raw_body: None,
                url,
            });
        }
        // Streaming was requested but the upstream answered with a plain JSON
        // body. Several providers do this for models that cannot stream; the
        // body is small, so read it and let the caller degrade gracefully
        // instead of feeding JSON to an SSE parser.

        let text = response
            .text()
            .await
            .map_err(|e| CoreError::Transport(format!("reading upstream body failed: {e}")))?;

        let json = serde_json::from_str::<Value>(&text).ok();

        // Some providers ignore `stream:false` and answer with an SSE body.
        // Hand it back as a byte stream so the caller can fold it into JSON
        // (upstream's `handleForcedSSEToJson`, docs/01 §10) instead of failing.
        if json.is_none() && is_event_stream(&headers) {
            let bytes = Bytes::from(text);
            let stream: ByteStream =
                Box::new(futures::stream::iter(vec![Ok::<Bytes, CoreError>(bytes)]));
            return Ok(UpstreamResponse {
                status,
                headers,
                body: Some(stream),
                json: None,
                raw_body: None,
                url,
            });
        }

        if json.is_none() && (200..300).contains(&status) {
            return Err(CoreError::Protocol(format!(
                "upstream returned non-JSON body (HTTP {status}): {}",
                truncate(&text, 200)
            )));
        }

        Ok(UpstreamResponse {
            status,
            headers,
            body: None,
            json,
            raw_body: Some(text),
            url,
        })
    }
}

/// A pre-canned response, for tests and for offline modes.
#[derive(Debug, Clone)]
pub struct StaticExecutor {
    provider: String,
    status: u16,
    json: Value,
}

impl StaticExecutor {
    pub fn ok(provider: impl Into<String>, json: Value) -> Self {
        StaticExecutor {
            provider: provider.into(),
            status: 200,
            json,
        }
    }

    pub fn with_status(mut self, status: u16) -> Self {
        self.status = status;
        self
    }
}

#[async_trait]
impl Executor for StaticExecutor {
    fn provider(&self) -> &str {
        &self.provider
    }

    async fn execute(
        &self,
        spec: &RequestSpec,
        _body: Value,
    ) -> Result<UpstreamResponse, CoreError> {
        Ok(UpstreamResponse {
            status: self.status,
            headers: HeaderMap::new(),
            body: None,
            json: Some(self.json.clone()),
            raw_body: Some(self.json.to_string()),
            url: spec.url.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn claude_auth_uses_x_api_key() {
        let spec = RequestSpec::new("http://x/v1/messages", ProviderFormat::Claude)
            .with_api_key(Some("sk-ant-1".into()));
        let headers = spec.headers().unwrap();
        assert_eq!(headers.get("x-api-key").unwrap(), "sk-ant-1");
        assert!(headers.get("authorization").is_none());
        assert_eq!(headers.get("anthropic-version").unwrap(), ANTHROPIC_VERSION);
    }

    #[test]
    fn openai_auth_uses_bearer() {
        let spec = RequestSpec::new("http://x/v1/chat/completions", ProviderFormat::OpenAi)
            .with_api_key(Some("sk-1".into()));
        let headers = spec.headers().unwrap();
        assert_eq!(headers.get("authorization").unwrap(), "Bearer sk-1");
        assert!(headers.get("x-api-key").is_none());
    }

    #[test]
    fn stream_requests_ask_for_sse() {
        let spec = RequestSpec::new("http://x", ProviderFormat::OpenAi).with_stream(true);
        let headers = spec.headers().unwrap();
        assert_eq!(headers.get("accept").unwrap(), "text/event-stream");
    }

    #[test]
    fn empty_api_key_is_omitted() {
        let spec = RequestSpec::new("http://x", ProviderFormat::OpenAi)
            .with_api_key(Some("  ".into()));
        let headers = spec.headers().unwrap();
        assert!(headers.get("authorization").is_none());
    }

    #[test]
    fn registry_headers_are_applied() {
        let spec = RequestSpec::new("http://x", ProviderFormat::Claude)
            .with_header("Anthropic-Beta", "interleaved-thinking-2025-05-14");
        let headers = spec.headers().unwrap();
        assert_eq!(headers.get("anthropic-beta").unwrap(), "interleaved-thinking-2025-05-14");
    }

    #[test]
    fn upstream_error_message_prefers_error_message() {
        let body = json!({"error": {"message": "rate limited", "type": "rate_limit_error"}});
        assert_eq!(extract_upstream_message(&body).as_deref(), Some("rate limited"));
        let flat = json!({"message": "bad request"});
        assert_eq!(extract_upstream_message(&flat).as_deref(), Some("bad request"));
        assert_eq!(extract_upstream_message(&json!({})), None);
    }

    #[test]
    fn into_error_carries_status_and_message() {
        let resp = UpstreamResponse {
            status: 429,
            headers: HeaderMap::new(),
            body: None,
            json: Some(json!({"error": {"message": "slow down"}})),
            raw_body: Some("{}".into()),
            url: "http://x".into(),
        };
        let err = resp.into_error();
        assert_eq!(err.status(), 429);
        assert!(err.to_string().contains("slow down"));
    }

    #[test]
    fn event_stream_detection() {
        let mut headers = HeaderMap::new();
        assert!(is_event_stream(&headers), "missing content-type assumes SSE");

        headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
        assert!(is_event_stream(&headers));

        headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        assert!(!is_event_stream(&headers));

        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        assert!(!is_event_stream(&headers));
    }

    #[test]
    fn truncate_respects_char_boundaries() {
        let s = "abcdefghij";
        assert_eq!(truncate(s, 5), "abcde…");
        assert_eq!(truncate("héllo", 2), "h…");
        assert_eq!(truncate("short", 100), "short");
    }
}
