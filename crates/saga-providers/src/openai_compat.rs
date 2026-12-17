use crate::{Executor, UpstreamError};
use async_trait::async_trait;
use saga_core::ModelTarget;

/// Plain OpenAI-compatible upstream: `POST {base_url}/chat/completions`.
pub struct OpenAiCompat {
    client: reqwest::Client,
    base_url: String,
}

impl OpenAiCompat {
    pub fn new(client: reqwest::Client, base_url: impl Into<String>) -> Self {
        Self { client, base_url: base_url.into().trim_end_matches('/').to_string() }
    }

    pub fn url(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }
}

#[async_trait]
impl Executor for OpenAiCompat {
    async fn chat(
        &self,
        target: &ModelTarget,
        api_key: &str,
        mut body: serde_json::Value,
    ) -> Result<reqwest::Response, UpstreamError> {
        body["model"] = serde_json::Value::String(target.model.clone());
        let resp = self.client.post(self.url()).bearer_auth(api_key).json(&body).send().await?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        let status = resp.status().as_u16();
        let retry_after_ms = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .map(|s| s * 1000);
        let message = resp.text().await.unwrap_or_default();
        Err(UpstreamError::Status { status, message, retry_after_ms })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_strips_trailing_slash() {
        let e = OpenAiCompat::new(reqwest::Client::new(), "https://x.invalid/v1/");
        assert_eq!(e.url(), "https://x.invalid/v1/chat/completions");
    }
}
