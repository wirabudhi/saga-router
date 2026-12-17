//! Errors from building, sending and reading upstream requests.

use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CoreError {
    /// The client asked for a model or combo that is not configured.
    InvalidModel(String),
    /// The request body is unusable.
    InvalidRequest(String),
    /// Upstream answered with a non-2xx status.
    Upstream { status: u16, message: String, body: Option<String> },
    /// Connect, TLS, timeout or body read failure.
    Transport(String),
    /// Upstream answered 2xx with something we cannot read.
    Protocol(String),
}

impl CoreError {
    pub fn upstream(status: u16, message: impl Into<String>, body: Option<String>) -> Self {
        CoreError::Upstream { status, message: message.into(), body }
    }

    /// HTTP status to answer the client with.
    pub fn status(&self) -> u16 {
        match self {
            CoreError::InvalidModel(_) | CoreError::InvalidRequest(_) => 400,
            CoreError::Upstream { status, .. } if (400..600).contains(status) => *status,
            CoreError::Upstream { .. } | CoreError::Transport(_) | CoreError::Protocol(_) => 502,
        }
    }

    pub fn message(&self) -> &str {
        match self {
            CoreError::InvalidModel(m)
            | CoreError::InvalidRequest(m)
            | CoreError::Transport(m)
            | CoreError::Protocol(m) => m,
            CoreError::Upstream { message, .. } => message,
        }
    }

    /// OpenAI-style error envelope.
    pub fn to_openai_json(&self) -> Value {
        let (kind, code) = match self {
            CoreError::InvalidModel(_) => ("invalid_request_error", "model_not_found".to_string()),
            CoreError::InvalidRequest(_) => ("invalid_request_error", "invalid_request".to_string()),
            CoreError::Upstream { status: 429, .. } => ("rate_limit_error", "429".to_string()),
            CoreError::Upstream { status, .. } => ("upstream_error", status.to_string()),
            CoreError::Transport(_) => ("upstream_error", "transport".to_string()),
            CoreError::Protocol(_) => ("upstream_error", "protocol".to_string()),
        };
        json!({ "error": { "message": self.message(), "type": kind, "code": code } })
    }
}

impl std::fmt::Display for CoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CoreError::Upstream { status, message, .. } => write!(f, "upstream {status}: {message}"),
            other => f.write_str(other.message()),
        }
    }
}

impl std::error::Error for CoreError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses() {
        assert_eq!(CoreError::InvalidModel("x".into()).status(), 400);
        assert_eq!(CoreError::upstream(429, "slow", None).status(), 429);
        assert_eq!(CoreError::upstream(302, "redirect", None).status(), 502);
        assert_eq!(CoreError::Transport("down".into()).status(), 502);
    }

    #[test]
    fn rate_limit_envelope() {
        let v = CoreError::upstream(429, "slow down", None).to_openai_json();
        assert_eq!(v["error"]["type"], "rate_limit_error");
        assert_eq!(v["error"]["message"], "slow down");
    }
}
