//! Wire formats. One module per client/provider dialect.
//!
//! Everything here is plain `serde` data: no I/O, no globals, so the
//! translators can be unit-tested against fixtures without a server.

pub mod anthropic;
pub mod openai;

/// Client dialect of an inbound request / upstream dialect of an outbound one.
///
/// Upstream calls this `FORMATS` (`open-sse/translator/formats.js`); only the
/// formats M1 actually executes are listed here. Unknown formats are rejected
/// at parse time rather than silently coerced.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    OpenAi,
    Claude,
}

impl Format {
    pub fn as_str(self) -> &'static str {
        match self {
            Format::OpenAi => "openai",
            Format::Claude => "claude",
        }
    }

    pub fn parse(s: &str) -> Option<Format> {
        match s.trim().to_ascii_lowercase().as_str() {
            "openai" | "openai-chat" => Some(Format::OpenAi),
            "claude" | "anthropic" | "anthropic-messages" => Some(Format::Claude),
            _ => None,
        }
    }
}

impl std::fmt::Display for Format {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_parsing_is_lenient_but_bounded() {
        assert_eq!(Format::parse("OpenAI"), Some(Format::OpenAi));
        assert_eq!(Format::parse(" anthropic "), Some(Format::Claude));
        assert_eq!(Format::parse("gemini"), None);
    }
}
