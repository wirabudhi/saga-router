//! Building and sending one upstream chat request.

use std::time::Duration;

use bytes::Bytes;
use futures::stream::Stream;
use futures::StreamExt;
use reqwest::header::{HeaderMap, HeaderName, HeaderValue, ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::Value;

use crate::error::CoreError;
use crate::quirks::codebuddy::{self, Variant};

/// Byte stream of an upstream response body.
pub type ByteStream = Box<dyn Stream<Item = Result<Bytes, CoreError>> + Send + Unpin>;

/// How a provider is spoken to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderKind {
    /// Any OpenAI-compatible `/chat/completions` endpoint.
    OpenAi,
    CodeBuddyCn,
    CodeBuddyIntl,
}

impl ProviderKind {
    pub fn codebuddy(self) -> Option<Variant> {
        match self {
            ProviderKind::OpenAi => None,
            ProviderKind::CodeBuddyCn => Some(Variant::Cn),
            ProviderKind::CodeBuddyIntl => Some(Variant::Intl),
        }
    }

    /// Endpoint used when the config gives no `base_url`.
    pub fn default_base_url(self) -> Option<&'static str> {
        match self {
            ProviderKind::OpenAi => None,
            ProviderKind::CodeBuddyCn => Some("https://copilot.tencent.com/v2"),
            ProviderKind::CodeBuddyIntl => Some("https://www.codebuddy.ai/v2"),
        }
    }
}

/// Everything needed for one upstream call.
#[derive(Debug, Clone)]
pub struct RequestSpec {
    pub url: String,
    pub token: Option<String>,
    pub headers: Vec<(String, String)>,
    pub stream: bool,
}

impl RequestSpec {
    fn header_map(&self) -> Result<HeaderMap, CoreError> {
        let mut map = HeaderMap::new();
        map.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
        if self.stream {
            map.insert(ACCEPT, HeaderValue::from_static("text/event-stream"));
        }
        if let Some(token) = self.token.as_deref().filter(|t| !t.trim().is_empty()) {
            let value = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| CoreError::InvalidRequest("account token is not a valid header value".into()))?;
            map.insert(AUTHORIZATION, value);
        }
        for (name, value) in &self.headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|_| CoreError::InvalidRequest(format!("bad header name: {name}")))?;
            let value = HeaderValue::from_str(value)
                .map_err(|_| CoreError::InvalidRequest(format!("bad header value for {name}")))?;
            map.insert(name, value);
        }
        Ok(map)
    }
}

/// `…/chat/completions` from a base URL (`https://host/v1`) or a full endpoint.
pub fn chat_url(base: &str) -> String {
    let base = base.trim().trim_end_matches('/');
    if base.ends_with("/chat/completions") {
        base.to_string()
    } else {
        format!("{base}/chat/completions")
    }
}

/// Turn the client's OpenAI body into the upstream request.
///
/// The body passes through untouched except `model` (the upstream name) and
/// `stream`. CodeBuddy always streams; the server folds the stream back into
/// JSON for clients that did not ask for one. Returns the spec and body.
pub fn build_request(
    kind: ProviderKind,
    base_url: Option<&str>,
    token: Option<&str>,
    upstream_model: &str,
    client_body: &Value,
    client_stream: bool,
) -> Result<(RequestSpec, Value), CoreError> {
    let base = base_url
        .filter(|b| !b.trim().is_empty())
        .or(kind.default_base_url())
        .ok_or_else(|| CoreError::InvalidRequest("provider has no base_url".into()))?;

    let mut body = client_body.clone();
    let obj = body
        .as_object_mut()
        .ok_or_else(|| CoreError::InvalidRequest("request body must be a JSON object".into()))?;
    obj.insert("model".into(), Value::String(upstream_model.to_string()));
    let stream = client_stream || kind.codebuddy().is_some();
    obj.insert("stream".into(), Value::Bool(stream));

    let mut headers = Vec::new();
    if let Some(variant) = kind.codebuddy() {
        codebuddy::shape_body(variant, &mut body);
        headers.extend(
            codebuddy::static_headers(variant)
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string())),
        );
        headers.extend(codebuddy::request_id_headers());
    }

    Ok((
        RequestSpec { url: chat_url(base), token: token.map(str::to_string), headers, stream },
        body,
    ))
}

/// An upstream answer: status line plus an unbuffered body.
pub struct UpstreamResponse {
    pub status: u16,
    pub is_event_stream: bool,
    pub body: ByteStream,
}

impl UpstreamResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// Read the whole body (bounded) as text.
    pub async fn text(mut self, limit: usize) -> Result<String, CoreError> {
        let mut buf = Vec::new();
        while let Some(chunk) = self.body.next().await {
            let chunk = chunk?;
            let room = limit.saturating_sub(buf.len());
            buf.extend_from_slice(&chunk[..chunk.len().min(room)]);
            if buf.len() >= limit {
                break;
            }
        }
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }

    /// Turn a non-2xx answer into an error carrying the upstream message.
    pub async fn into_error(self) -> CoreError {
        let status = self.status;
        let text = self.text(64 * 1024).await.unwrap_or_default();
        let message = serde_json::from_str::<Value>(&text)
            .ok()
            .and_then(|v| extract_message(&v))
            .unwrap_or_else(|| {
                if text.trim().is_empty() {
                    format!("upstream returned HTTP {status}")
                } else {
                    text.chars().take(500).collect()
                }
            });
        CoreError::upstream(status, message, Some(text))
    }
}

/// Best-effort error message from common error envelopes.
pub fn extract_message(v: &Value) -> Option<String> {
    v.pointer("/error/message")
        .or_else(|| v.get("message"))
        .or_else(|| v.get("msg"))
        .or_else(|| v.get("error").filter(|e| e.is_string()))
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Shared HTTP client (connection pool reused across requests).
#[derive(Debug, Clone)]
pub struct Upstream {
    client: reqwest::Client,
    /// Whole-call timeout for non-streaming requests. Streams are unbounded.
    pub request_timeout: Duration,
}

impl Upstream {
    /// The shared HTTP client (also used for token refresh).
    pub fn client(&self) -> &reqwest::Client {
        &self.client
    }

    pub fn new() -> Result<Self, CoreError> {
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(8)
            .build()
            .map_err(|e| CoreError::Transport(format!("http client: {e}")))?;
        Ok(Upstream { client, request_timeout: Duration::from_secs(600) })
    }

    pub async fn send(&self, spec: &RequestSpec, body: &Value) -> Result<UpstreamResponse, CoreError> {
        let mut req = self.client.post(&spec.url).headers(spec.header_map()?).json(body);
        if !spec.stream {
            req = req.timeout(self.request_timeout);
        }
        let resp = req.send().await.map_err(|e| {
            if e.is_timeout() {
                CoreError::Transport(format!("upstream timeout: {e}"))
            } else if e.is_connect() {
                CoreError::Transport(format!("cannot connect to upstream: {e}"))
            } else {
                CoreError::Transport(e.to_string())
            }
        })?;
        let status = resp.status().as_u16();
        let is_event_stream = resp
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|ct| ct.contains("text/event-stream"));
        let body: ByteStream = Box::new(
            resp.bytes_stream()
                .map(|r| r.map_err(|e| CoreError::Transport(e.to_string()))),
        );
        Ok(UpstreamResponse { status, is_event_stream, body })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chat_url_accepts_base_or_full_endpoint() {
        assert_eq!(chat_url("https://x/v1"), "https://x/v1/chat/completions");
        assert_eq!(chat_url("https://x/v1/"), "https://x/v1/chat/completions");
        assert_eq!(chat_url("https://x/v1/chat/completions"), "https://x/v1/chat/completions");
    }

    #[test]
    fn openai_body_passes_through_with_model_and_stream() {
        let client = json!({"model": "lyber/m", "messages": [], "temperature": 0.2, "tools": [{"x": 1}]});
        let (spec, body) =
            build_request(ProviderKind::OpenAi, Some("https://u/v1"), Some("k"), "m", &client, false).unwrap();
        assert_eq!(spec.url, "https://u/v1/chat/completions");
        assert!(!spec.stream);
        assert_eq!(body["model"], "m");
        assert_eq!(body["stream"], false);
        assert_eq!(body["temperature"], 0.2);
        assert_eq!(body["tools"], json!([{"x": 1}]));
        assert!(spec.headers.is_empty());
        let h = spec.header_map().unwrap();
        assert_eq!(h[AUTHORIZATION], "Bearer k");
    }

    #[test]
    fn openai_requires_base_url() {
        let err = build_request(ProviderKind::OpenAi, None, None, "m", &json!({}), false).unwrap_err();
        assert!(matches!(err, CoreError::InvalidRequest(_)));
    }

    #[test]
    fn codebuddy_forces_stream_and_adds_headers() {
        let client = json!({"messages": [{"role": "user", "content": "hi"}]});
        let (spec, body) =
            build_request(ProviderKind::CodeBuddyIntl, None, Some("t"), "glm-5.2", &client, false).unwrap();
        assert_eq!(spec.url, "https://www.codebuddy.ai/v2/chat/completions");
        assert!(spec.stream);
        assert_eq!(body["stream"], true);
        assert!(spec.headers.iter().any(|(n, v)| n == "X-IDE-Type" && v == "IDE"));
        assert!(spec.headers.iter().any(|(n, _)| n == "X-Request-ID"));
        assert_eq!(body["messages"][0]["role"], "system");
    }

    #[test]
    fn error_messages_from_common_shapes() {
        assert_eq!(extract_message(&json!({"error": {"message": "a"}})).as_deref(), Some("a"));
        assert_eq!(extract_message(&json!({"msg": "b"})).as_deref(), Some("b"));
        assert_eq!(extract_message(&json!({"error": "c"})).as_deref(), Some("c"));
    }
}
