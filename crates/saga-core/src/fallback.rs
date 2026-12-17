//! Should a failed upstream call move on to the next account, and how long
//! should the failing account rest?

/// First exponential backoff step for rate limits.
pub const BACKOFF_BASE_MS: u64 = 2_000;
/// Longest exponential backoff step.
pub const BACKOFF_MAX_MS: u64 = 300_000;
pub const BACKOFF_MAX_LEVEL: u32 = 15;
/// Cooldown after a transport error or 5xx.
pub const TRANSIENT_COOLDOWN_MS: u64 = 30_000;
/// Cooldown after an auth/billing/not-found answer (401/402/403/404).
pub const AUTH_COOLDOWN_MS: u64 = 120_000;
/// Short cooldown for a refusal that usually clears quickly.
pub const SHORT_COOLDOWN_MS: u64 = 5_000;
/// Upper bound for a provider-announced reset time.
pub const MAX_RATE_LIMIT_COOLDOWN_MS: u64 = 1_800_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    /// Try the next account / combo entry.
    pub fallback: bool,
    /// How long this account should rest for this model (0 = not at all).
    pub cooldown_ms: u64,
    /// Backoff level to store for this account.
    pub backoff_level: u32,
}

/// Exponential backoff: 2 s, 4 s, 8 s … capped at 5 minutes.
pub fn backoff_ms(level: u32) -> u64 {
    let shift = level.saturating_sub(1);
    BACKOFF_BASE_MS
        .saturating_mul(1u64.checked_shl(shift).unwrap_or(u64::MAX))
        .min(BACKOFF_MAX_MS)
}

enum Action {
    Backoff,
    Cooldown(u64),
}

/// Error text that means "this account cannot serve this now", whatever the
/// status. Checked in order, before the status rules.
const TEXT_RULES: &[(&str, Action)] = &[
    ("no credentials", Action::Cooldown(AUTH_COOLDOWN_MS)),
    ("request not allowed", Action::Cooldown(SHORT_COOLDOWN_MS)),
    ("improperly formed request", Action::Cooldown(AUTH_COOLDOWN_MS)),
    ("rate limit", Action::Backoff),
    ("too many requests", Action::Backoff),
    ("rate_limit_exceeded", Action::Backoff),
    ("tokens per minute", Action::Backoff),
    ("requests per minute", Action::Backoff),
    ("exceeded your current quota", Action::Backoff),
    ("quota exceeded", Action::Backoff),
    ("insufficient credit", Action::Backoff),
    ("credit balance is too low", Action::Backoff),
    ("capacity", Action::Backoff),
    ("overloaded", Action::Backoff),
];

/// CodeBuddy international only: its gateway rejects a whole account this way.
const CODEBUDDY_INTL_TEXT_RULES: &[(&str, Action)] = &[
    ("request illegal", Action::Backoff),
    ("conversation id missing", Action::Backoff),
];

/// Classify an upstream failure. `status` is 0 for transport errors.
/// `codebuddy_intl` turns on the CodeBuddy international text rules.
pub fn decide(status: u16, error_text: &str, backoff_level: u32, codebuddy_intl: bool) -> Decision {
    let text = error_text.to_lowercase();
    let rules = if codebuddy_intl { CODEBUDDY_INTL_TEXT_RULES } else { &[] }
        .iter()
        .chain(TEXT_RULES.iter());
    for (needle, action) in rules {
        if text.contains(needle) {
            return apply(action, backoff_level);
        }
    }
    match status {
        401..=404 => apply(&Action::Cooldown(AUTH_COOLDOWN_MS), backoff_level),
        429 => apply(&Action::Backoff, backoff_level),
        // Other 4xx: the request itself is wrong; another account won't help.
        400..=499 => Decision { fallback: false, cooldown_ms: 0, backoff_level },
        _ => apply(&Action::Cooldown(TRANSIENT_COOLDOWN_MS), backoff_level),
    }
}

fn apply(action: &Action, backoff_level: u32) -> Decision {
    match action {
        Action::Backoff => {
            let level = (backoff_level + 1).min(BACKOFF_MAX_LEVEL);
            Decision { fallback: true, cooldown_ms: backoff_ms(level), backoff_level: level }
        }
        Action::Cooldown(ms) => Decision { fallback: true, cooldown_ms: *ms, backoff_level },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_doubles_and_caps() {
        assert_eq!(backoff_ms(1), 2_000);
        assert_eq!(backoff_ms(2), 4_000);
        assert_eq!(backoff_ms(4), 16_000);
        assert_eq!(backoff_ms(15), BACKOFF_MAX_MS);
    }

    #[test]
    fn rate_limits_back_off() {
        let d = decide(429, "", 0, false);
        assert!(d.fallback);
        assert_eq!((d.cooldown_ms, d.backoff_level), (2_000, 1));
        let d = decide(429, "", 3, false);
        assert_eq!((d.cooldown_ms, d.backoff_level), (16_000, 4));
    }

    #[test]
    fn auth_errors_cool_down_without_backoff() {
        let d = decide(401, "bad key", 2, false);
        assert!(d.fallback);
        assert_eq!((d.cooldown_ms, d.backoff_level), (AUTH_COOLDOWN_MS, 2));
    }

    #[test]
    fn bad_requests_do_not_fall_back() {
        let d = decide(400, "context_length_exceeded", 0, false);
        assert!(!d.fallback);
        assert_eq!(d.cooldown_ms, 0);
    }

    #[test]
    fn text_beats_status() {
        assert!(decide(400, "Quota exceeded for today", 0, false).fallback);
        assert!(!decide(400, "Request illegal", 0, false).fallback);
        assert!(decide(400, "Request illegal", 0, true).fallback);
    }

    #[test]
    fn newer_text_rules() {
        for s in ["Rate_limit_exceeded", "Limit 30000 tokens per minute", "50 requests per minute",
                  "You exceeded your current quota"] {
            let d = decide(400, s, 0, false);
            assert!(d.fallback && d.backoff_level == 1, "{s}");
        }
        assert_eq!(decide(400, "Request not allowed", 0, false).cooldown_ms, SHORT_COOLDOWN_MS);
        assert_eq!(decide(400, "Improperly formed request.", 0, false).cooldown_ms, AUTH_COOLDOWN_MS);
    }

    #[test]
    fn server_and_transport_errors_are_transient() {
        assert_eq!(decide(503, "", 0, false).cooldown_ms, TRANSIENT_COOLDOWN_MS);
        assert_eq!(decide(0, "connection refused", 0, false).cooldown_ms, TRANSIENT_COOLDOWN_MS);
    }
}
