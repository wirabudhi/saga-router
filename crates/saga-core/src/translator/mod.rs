//! Format translators (docs/01 §10).
//!
//! Upstream uses a pair registry with OpenAI as the pivot format. M1 needs only
//! three pairs, so they are called directly instead of through a registry —
//! the pivot indirection buys nothing when there are four combinations total:
//!
//! | client  | upstream | request                          | stream response                       |
//! |---------|----------|----------------------------------|---------------------------------------|
//! | openai  | openai   | [`openai_passthrough`]           | pass-through + model echo             |
//! | openai  | claude   | [`request_openai_to_anthropic`]  | [`response_anthropic_to_openai`]      |
//! | claude  | claude   | pass-through                     | pass-through                          |
//! | claude  | openai   | [`request_anthropic_to_openai`]  | [`response_openai_to_anthropic`]      |
//!
//! Translation is pure: no I/O, no clock reads (timestamps are injected), so
//! every path is unit-testable against fixtures.

pub mod openai_passthrough;
pub mod request_anthropic_to_openai;
pub mod request_openai_to_anthropic;
pub mod response_anthropic_to_openai;
pub mod response_openai_to_anthropic;
pub mod gemini;
pub use gemini::{gemini_response_to_openai, openai_request_to_gemini};

use crate::wire::Format;

/// Which translator pair applies to a client/upstream format combination.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslationPath {
    /// OpenAI in, OpenAI out — normalize only.
    OpenAiPassthrough,
    /// OpenAI in, Anthropic out.
    OpenAiToClaude,
    /// Anthropic in, Anthropic out — normalize only.
    ClaudePassthrough,
    /// Anthropic in, OpenAI out.
    ClaudeToOpenAi,
}

impl TranslationPath {
    pub fn between(client: Format, upstream: Format) -> TranslationPath {
        match (client, upstream) {
            (Format::OpenAi, Format::OpenAi) => TranslationPath::OpenAiPassthrough,
            (Format::OpenAi, Format::Claude) => TranslationPath::OpenAiToClaude,
            (Format::Claude, Format::Claude) => TranslationPath::ClaudePassthrough,
            (Format::Claude, Format::OpenAi) => TranslationPath::ClaudeToOpenAi,
        }
    }

    /// True when the body must be rewritten before it goes upstream.
    pub fn rewrites_request(self) -> bool {
        matches!(
            self,
            TranslationPath::OpenAiToClaude | TranslationPath::ClaudeToOpenAi
        )
    }

    /// True when upstream SSE events must be re-rendered for the client.
    pub fn rewrites_stream(self) -> bool {
        matches!(
            self,
            TranslationPath::OpenAiToClaude | TranslationPath::ClaudeToOpenAi
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn path_matrix_is_total() {
        assert_eq!(
            TranslationPath::between(Format::OpenAi, Format::Claude),
            TranslationPath::OpenAiToClaude
        );
        assert_eq!(
            TranslationPath::between(Format::Claude, Format::OpenAi),
            TranslationPath::ClaudeToOpenAi
        );
        assert_eq!(
            TranslationPath::between(Format::OpenAi, Format::OpenAi),
            TranslationPath::OpenAiPassthrough
        );
        assert_eq!(
            TranslationPath::between(Format::Claude, Format::Claude),
            TranslationPath::ClaudePassthrough
        );
        assert!(TranslationPath::OpenAiToClaude.rewrites_request());
        assert!(!TranslationPath::OpenAiPassthrough.rewrites_request());
        assert!(!TranslationPath::ClaudePassthrough.rewrites_stream());
    }
}
