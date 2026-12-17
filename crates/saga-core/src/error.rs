//! Error type shared by the resolver, translators and executors.
//!
//! Every variant maps to an HTTP status + an OpenAI-shaped error envelope
//! (`{"error":{"message","type","code"}}`), which is what the server returns
//! for both `/v1/chat/completions` and `/v1/messages` clients — upstream does
//! the same (`open-sse/config/errorConfig.js`).

use crate::wire::openai::{ApiError, ApiErrorBody};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    /// Model string could not be resolved to `(provider, model)`.
    InvalidModel(String),
    /// Request body failed validation or translation.
    InvalidRequest(String),
    /// Upstream returned a non-2xx status.
    Upstream {
        status: u16,
        message: String,
        body: Option<String>,
    },
    /// Transport failure (connect, TLS, timeout, body error).
    Transport(String),
    /// Upstream spoke a dialect we cannot parse.
    Protocol(String),
}

impl CoreError {
    pub fn upstream(status: u16, message: impl Into<String>, body: Option<String>) -> Self {
        CoreError::Upstream {
            status,
            message: message.into(),
            body,
        }
    }

    /// HTTP status the proxy should answer with.
    pub fn status(&self) -> u16 {
        match self {
            CoreError::InvalidModel(_) | CoreError::InvalidRequest(_) => 400,
            CoreError::Upstream { status, .. } => {
                // 5xx upstream stays 5xx; 4xx is forwarded verbatim so clients
                // can act on 429/401 (upstream parity: errorConfig mapping).
                if (400..600).contains(status) {
                    *status
                } else {
                    502
                }
            }
            CoreError::Transport(_) => 502,
            CoreError::Protocol(_) => 502,
        }
    }

    pub fn to_openai_body(&self) -> ApiErrorBody {
        let error = match self {
            CoreError::InvalidModel(m) => {
                ApiError::new(m.clone(), "invalid_request_error", Some("invalid_model".into()))
            }
            CoreError::InvalidRequest(m) => ApiError::invalid_request(m.clone()),
            CoreError::Upstream { status, message, .. } => ApiError::new(
                message.clone(),
                if *status == 429 { "rate_limit_error" } else { "upstream_error" },
                Some(status.to_string()),
            ),
            CoreError::Transport(m) => {
                ApiError::new(m.clone(), "upstream_error", Some("transport".into()))
            }
            CoreError::Protocol(m) => {
                ApiError::new(m.clone(), "upstream_error", Some("protocol".into()))
            }
        };
        ApiErrorBody { error }
    }

    /// Anthropic-shaped envelope for `/v1/messages` clients
    /// (`{"type":"error","error":{"type","message"}}`).
    pub fn to_anthropic_body(&self) -> serde_json::Value {
        let (kind, message) = match self {
            CoreError::InvalidModel(m) | CoreError::InvalidRequest(m) => {
                ("invalid_request_error", m.clone())
            }
            CoreError::Upstream { status, message, .. } => {
                let kind = match status {
                    401 => "authentication_error",
                    403 => "permission_error",
                    404 => "not_found_error",
                    413 => "request_too_large",
                    429 => "rate_limit_error",
                    529 => "overloaded_error",
                    _ => "api_error",
                };
                (kind, message.clone())
            }
            CoreError::Transport(m) | CoreError::Protocol(m) => ("api_error", m.clone()),
        };
        serde_json::json!({
            "type": "error",
            "error": { "type": kind, "message": message }
        })
    }
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CoreError::InvalidModel(m) => write!(f, "invalid model: {m}"),
            CoreError::InvalidRequest(m) => write!(f, "invalid request: {m}"),
            CoreError::Upstream { status, message, .. } => {
                write!(f, "upstream {status}: {message}")
            }
            CoreError::Transport(m) => write!(f, "transport: {m}"),
            CoreError::Protocol(m) => write!(f, "protocol: {m}"),
        }
    }
}

impl std::error::Error for CoreError {}

impl From<reqwest::Error> for CoreError {
    fn from(e: reqwest::Error) -> Self {
        CoreError::Transport(e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_mapping_matches_error_classes() {
        assert_eq!(CoreError::InvalidModel("x".into()).status(), 400);
        assert_eq!(CoreError::upstream(429, "slow down", None).status(), 429);
        assert_eq!(CoreError::upstream(500, "boom", None).status(), 500);
        assert_eq!(CoreError::upstream(302, "moved", None).status(), 502);
        assert_eq!(CoreError::Transport("dns".into()).status(), 502);
    }

    #[test]
    fn anthropic_envelope_shape() {
        let v = CoreError::upstream(429, "rate", None).to_anthropic_body();
        assert_eq!(v["type"], "error");
        assert_eq!(v["error"]["type"], "rate_limit_error");
    }

    #[test]
    fn openai_envelope_shape() {
        let v = serde_json::to_value(CoreError::InvalidRequest("bad".into()).to_openai_body()).unwrap();
        assert_eq!(v["error"]["message"], "bad");
        assert_eq!(v["error"]["type"], "invalid_request_error");
    }
}
