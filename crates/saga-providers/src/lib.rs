//! Upstream executors. Fase 1: `openai_compat` (lyber, logits, river) and CodeBuddy.

pub mod openai_compat;

use async_trait::async_trait;
use saga_core::ModelTarget;

#[derive(Debug, thiserror::Error)]
pub enum UpstreamError {
    #[error("upstream request failed: {0}")]
    Transport(#[from] reqwest::Error),
    /// Upstream answered with a non-2xx status; `retry_after_ms` feeds account cooldown.
    #[error("upstream returned {status}: {message}")]
    Status { status: u16, message: String, retry_after_ms: Option<u64> },
}

/// Sends one OpenAI-shaped chat request to one upstream account.
#[async_trait]
pub trait Executor: Send + Sync {
    async fn chat(
        &self,
        target: &ModelTarget,
        api_key: &str,
        body: serde_json::Value,
    ) -> Result<reqwest::Response, UpstreamError>;
}
