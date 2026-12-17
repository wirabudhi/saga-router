//! Error classification and backoff rules for account fallback.
//!
//! Mirrors upstream `open-sse/config/errorConfig.js` and `open-sse/services/accountFallback.js`.

pub const BACKOFF_BASE_MS: u64 = 2000;
pub const BACKOFF_MAX_MS: u64 = 300_000; // 5 minutes
pub const BACKOFF_MAX_LEVEL: u32 = 15;
pub const TRANSIENT_COOLDOWN_MS: u64 = 30_000;
pub const MAX_RATE_LIMIT_COOLDOWN_MS: u64 = 1_800_000; // 30 minutes
pub const COOLDOWN_LONG_MS: u64 = 120_000; // 2 minutes
pub const COOLDOWN_SHORT_MS: u64 = 5_000; // 5 seconds
pub const MODEL_LOCK_PREFIX: &str = "modelLock_";
pub const MODEL_LOCK_ALL: &str = "modelLock___all";

/// Result of evaluating an error for account fallback and cooldown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FallbackDecision {
    /// Whether the error should trigger account fallback (switch to next account).
    pub should_fallback: bool,
    /// Cooldown duration in milliseconds before this account can be retried.
    pub cooldown_ms: u64,
    /// Updated backoff level for exponential backoff (remains unchanged if not backoff).
    pub new_backoff_level: u32,
    /// Whether the error is request-scoped (e.g., context length exceeded, malformed body).
    pub request_scoped: bool,
}

/// Calculate exponential backoff cooldown for rate limits.
///
/// level = max(0, backoff_level - 1)
/// cooldown = min(base * 2^level, max)
pub fn get_quota_cooldown(backoff_level: u32) -> u64 {
    let level = backoff_level.saturating_sub(1);
    let multiplier = 1u64.checked_shl(level).unwrap_or(u64::MAX);
    let cooldown = BACKOFF_BASE_MS.saturating_mul(multiplier);
    cooldown.min(BACKOFF_MAX_MS)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RuleAction {
    Cooldown(u64),
    Backoff,
}

struct TextRule {
    provider: Option<&'static str>,
    text: &'static str,
    action: RuleAction,
}

const TEXT_RULES: &[TextRule] = &[
    TextRule {
        provider: Some("codex"),
        text: "model is not supported when using codex with a chatgpt account",
        action: RuleAction::Cooldown(MAX_RATE_LIMIT_COOLDOWN_MS),
    },
    TextRule {
        provider: Some("codebuddy-intl"),
        text: "request illegal",
        action: RuleAction::Backoff,
    },
    TextRule {
        provider: Some("codebuddy-intl"),
        text: "conversation id missing",
        action: RuleAction::Backoff,
    },
    TextRule {
        provider: None,
        text: "no credentials",
        action: RuleAction::Cooldown(COOLDOWN_LONG_MS),
    },
    TextRule {
        provider: None,
        text: "request not allowed",
        action: RuleAction::Cooldown(COOLDOWN_SHORT_MS),
    },
    TextRule {
        provider: None,
        text: "improperly formed request",
        action: RuleAction::Cooldown(COOLDOWN_LONG_MS),
    },
    TextRule {
        provider: None,
        text: "rate limit",
        action: RuleAction::Backoff,
    },
    TextRule {
        provider: None,
        text: "too many requests",
        action: RuleAction::Backoff,
    },
    TextRule {
        provider: None,
        text: "quota exceeded",
        action: RuleAction::Backoff,
    },
    TextRule {
        provider: None,
        text: "insufficient credit",
        action: RuleAction::Backoff,
    },
    TextRule {
        provider: None,
        text: "credit balance is too low",
        action: RuleAction::Backoff,
    },
    TextRule {
        provider: None,
        text: "capacity",
        action: RuleAction::Backoff,
    },
    TextRule {
        provider: None,
        text: "overloaded",
        action: RuleAction::Backoff,
    },
];

/// Check if an error should trigger account fallback and calculate cooldown.
///
/// Priority:
/// 1. Text-based rules (top-to-bottom, case-insensitive substring match)
/// 2. Status-based rules (401, 402, 403, 404, 429)
/// 3. Request-scoped client errors (other 4xx)
/// 4. Default: transient cooldown (30s)
pub fn check_fallback_error(
    status: u16,
    error_text: &str,
    backoff_level: u32,
    provider: Option<&str>,
) -> FallbackDecision {
    let lower_error = error_text.to_lowercase();

    if !lower_error.is_empty() {
        for rule in TEXT_RULES {
            if let Some(rule_provider) = rule.provider {
                if provider != Some(rule_provider) {
                    continue;
                }
            }
            if lower_error.contains(rule.text) {
                return match rule.action {
                    RuleAction::Backoff => {
                        let new_level = (backoff_level + 1).min(BACKOFF_MAX_LEVEL);
                        FallbackDecision {
                            should_fallback: true,
                            cooldown_ms: get_quota_cooldown(new_level),
                            new_backoff_level: new_level,
                            request_scoped: false,
                        }
                    }
                    RuleAction::Cooldown(ms) => FallbackDecision {
                        should_fallback: true,
                        cooldown_ms: ms,
                        new_backoff_level: backoff_level,
                        request_scoped: false,
                    },
                };
            }
        }
    }

    // Status-based rules
    match status {
        401 | 402 | 403 | 404 => FallbackDecision {
            should_fallback: true,
            cooldown_ms: COOLDOWN_LONG_MS,
            new_backoff_level: backoff_level,
            request_scoped: false,
        },
        429 => {
            let new_level = (backoff_level + 1).min(BACKOFF_MAX_LEVEL);
            FallbackDecision {
                should_fallback: true,
                cooldown_ms: get_quota_cooldown(new_level),
                new_backoff_level: new_level,
                request_scoped: false,
            }
        }
        // Request-scoped client errors (4xx other than 401, 402, 403, 404, 429)
        400..=499 => FallbackDecision {
            should_fallback: false,
            cooldown_ms: 0,
            new_backoff_level: backoff_level,
            request_scoped: true,
        },
        // Default unmatched: transient cooldown
        _ => FallbackDecision {
            should_fallback: true,
            cooldown_ms: TRANSIENT_COOLDOWN_MS,
            new_backoff_level: backoff_level,
            request_scoped: false,
        },
    }
}

/// Build the flat field key for a model lock.
pub fn build_model_lock_key(model: &str) -> String {
    format!("{MODEL_LOCK_PREFIX}{model}")
}

/// Get the flat field key for a model lock, or the global all-models key if model is None or empty.
pub fn get_model_lock_key(model: Option<&str>) -> String {
    match model {
        Some(m) if !m.is_empty() => build_model_lock_key(m),
        _ => MODEL_LOCK_ALL.to_string(),
    }
}

/// Howard Hinnant's `days_from_civil` algorithm (proleptic Gregorian calendar).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (month + 9) % 12; // Mar = 0
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse an ISO-8601 / RFC-3339 timestamp string into Unix epoch milliseconds.
pub fn parse_iso_to_epoch_ms(s: &str) -> Option<i64> {
    let s = s.trim();
    if s.len() < 19 {
        return None;
    }
    let bytes = s.as_bytes();
    if bytes[4] != b'-' || bytes[7] != b'-' {
        return None;
    }
    if bytes[10] != b'T' && bytes[10] != b't' && bytes[10] != b' ' {
        return None;
    }
    if bytes[13] != b':' || bytes[16] != b':' {
        return None;
    }

    let year = s[0..4].parse::<i64>().ok()?;
    let month = s[5..7].parse::<i64>().ok()?;
    let day = s[8..10].parse::<i64>().ok()?;
    let hour = s[11..13].parse::<i64>().ok()?;
    let minute = s[14..16].parse::<i64>().ok()?;
    let second = s[17..19].parse::<i64>().ok()?;

    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let mut utc_sec = days * 86_400 + hour * 3_600 + minute * 60 + second;

    let mut rem = &s[19..];
    let mut millis: i64 = 0;

    if rem.starts_with('.') || rem.starts_with(',') {
        rem = &rem[1..];
        let end = rem
            .find(|c: char| !c.is_ascii_digit())
            .unwrap_or(rem.len());
        let frac_str = &rem[..end];
        rem = &rem[end..];

        if !frac_str.is_empty() {
            let padded = match frac_str.len() {
                1 => format!("{frac_str}00"),
                2 => format!("{frac_str}0"),
                3 => frac_str.to_string(),
                _ => frac_str[..3].to_string(),
            };
            millis = padded.parse::<i64>().ok()?;
        }
    }

    if !rem.is_empty() {
        if rem.eq_ignore_ascii_case("z") {
            // UTC, offset = 0
        } else if rem.starts_with('+') || rem.starts_with('-') {
            let sign = if rem.starts_with('+') { 1 } else { -1 };
            let tz_part = &rem[1..];
            let (tz_h, tz_m) = if let Some((h_str, m_str)) = tz_part.split_once(':') {
                (h_str.parse::<i64>().ok()?, m_str.parse::<i64>().ok()?)
            } else if tz_part.len() == 4 {
                (
                    tz_part[0..2].parse::<i64>().ok()?,
                    tz_part[2..4].parse::<i64>().ok()?,
                )
            } else if tz_part.len() == 2 {
                (tz_part.parse::<i64>().ok()?, 0)
            } else {
                return None;
            };
            if tz_h > 23 || tz_m > 59 {
                return None;
            }
            let offset_sec = sign * (tz_h * 3600 + tz_m * 60);
            utc_sec -= offset_sec;
        } else {
            return None;
        }
    }

    Some(utc_sec * 1000 + millis)
}

/// Check if a model lock timestamp string is still in the future relative to `now_epoch_ms`.
pub fn is_model_lock_active(expiry_iso: Option<&str>, now_epoch_ms: i64) -> bool {
    match expiry_iso {
        Some(iso) => match parse_iso_to_epoch_ms(iso) {
            Some(expiry_ms) => expiry_ms > now_epoch_ms,
            None => false,
        },
        None => false,
    }
}

/// Format an epoch millisecond timestamp as ISO-8601 UTC string (`YYYY-MM-DDTHH:MM:SS.mmmZ`).
pub fn format_epoch_ms_to_iso8601(epoch_ms: i64) -> String {
    let epoch_ms = epoch_ms.max(0);
    let total_secs = epoch_ms / 1000;
    let ms = (epoch_ms % 1000) as u32;

    let days = total_secs / 86400;
    let sec_of_day = (total_secs % 86400) as u32;
    let h = sec_of_day / 3600;
    let minute = (sec_of_day % 3600) / 60;
    let s = sec_of_day % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };

    format!("{year:04}-{m:02}-{d:02}T{h:02}:{minute:02}:{s:02}.{ms:03}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_backoff_cooldown_calculation() {
        // level 0 or 1 -> 2000 ms
        assert_eq!(get_quota_cooldown(0), 2000);
        assert_eq!(get_quota_cooldown(1), 2000);
        assert_eq!(get_quota_cooldown(2), 4000);
        assert_eq!(get_quota_cooldown(3), 8000);
        assert_eq!(get_quota_cooldown(4), 16_000);
        assert_eq!(get_quota_cooldown(5), 32_000);
        assert_eq!(get_quota_cooldown(6), 64_000);
        assert_eq!(get_quota_cooldown(7), 128_000);
        assert_eq!(get_quota_cooldown(8), 256_000);
        assert_eq!(get_quota_cooldown(9), 300_000); // capped at 5 minutes
        assert_eq!(get_quota_cooldown(15), 300_000);
        assert_eq!(get_quota_cooldown(20), 300_000);
    }

    #[test]
    fn test_text_rules() {
        // codex specific rule
        let dec1 = check_fallback_error(
            400,
            "Model is not supported when using codex with a chatgpt account",
            0,
            Some("codex"),
        );
        assert!(dec1.should_fallback);
        assert_eq!(dec1.cooldown_ms, MAX_RATE_LIMIT_COOLDOWN_MS);
        assert_eq!(dec1.new_backoff_level, 0);
        assert!(!dec1.request_scoped);

        // codex specific rule ignored for other provider
        let dec2 = check_fallback_error(
            400,
            "Model is not supported when using codex with a chatgpt account",
            0,
            Some("openai"),
        );
        assert!(!dec2.should_fallback);
        assert!(dec2.request_scoped);

        // codebuddy-intl rules
        let dec3 = check_fallback_error(400, "Request illegal in current region", 0, Some("codebuddy-intl"));
        assert!(dec3.should_fallback);
        assert_eq!(dec3.cooldown_ms, 2000);
        assert_eq!(dec3.new_backoff_level, 1);

        let dec4 = check_fallback_error(400, "conversation id missing from context", 2, Some("codebuddy-intl"));
        assert!(dec4.should_fallback);
        assert_eq!(dec4.cooldown_ms, 8000);
        assert_eq!(dec4.new_backoff_level, 3);

        // Common text rules
        assert_eq!(
            check_fallback_error(500, "Error: no credentials provided", 0, None),
            FallbackDecision {
                should_fallback: true,
                cooldown_ms: COOLDOWN_LONG_MS,
                new_backoff_level: 0,
                request_scoped: false,
            }
        );

        assert_eq!(
            check_fallback_error(403, "Request not allowed for this key", 0, None),
            FallbackDecision {
                should_fallback: true,
                cooldown_ms: COOLDOWN_SHORT_MS,
                new_backoff_level: 0,
                request_scoped: false,
            }
        );

        assert_eq!(
            check_fallback_error(400, "Improperly formed request header", 0, None),
            FallbackDecision {
                should_fallback: true,
                cooldown_ms: COOLDOWN_LONG_MS,
                new_backoff_level: 0,
                request_scoped: false,
            }
        );

        // Rate limit / capacity wording triggers backoff
        let words = [
            "rate limit exceeded",
            "too many requests",
            "quota exceeded for today",
            "insufficient credit balance",
            "credit balance is too low",
            "server capacity exhausted",
            "system overloaded",
        ];
        for word in words {
            let dec = check_fallback_error(200, word, 1, None);
            assert!(dec.should_fallback, "failed for word: {word}");
            assert_eq!(dec.new_backoff_level, 2, "failed for word: {word}");
            assert_eq!(dec.cooldown_ms, 4000, "failed for word: {word}");
            assert!(!dec.request_scoped, "failed for word: {word}");
        }
    }

    #[test]
    fn test_status_rules() {
        // 401, 402, 403, 404 without matching text -> COOLDOWN_LONG_MS
        for status in [401, 402, 403, 404] {
            let dec = check_fallback_error(status, "some generic error", 0, None);
            assert_eq!(
                dec,
                FallbackDecision {
                    should_fallback: true,
                    cooldown_ms: COOLDOWN_LONG_MS,
                    new_backoff_level: 0,
                    request_scoped: false,
                }
            );
        }

        // 429 without matching text -> backoff
        let dec_429 = check_fallback_error(429, "", 0, None);
        assert_eq!(
            dec_429,
            FallbackDecision {
                should_fallback: true,
                cooldown_ms: 2000,
                new_backoff_level: 1,
                request_scoped: false,
            }
        );

        // 400 without matching text -> request_scoped (not an account fallback)
        let dec_400 = check_fallback_error(400, "context length exceeded", 0, None);
        assert_eq!(
            dec_400,
            FallbackDecision {
                should_fallback: false,
                cooldown_ms: 0,
                new_backoff_level: 0,
                request_scoped: true,
            }
        );

        // 500 without matching text -> transient cooldown
        let dec_500 = check_fallback_error(500, "internal server error", 0, None);
        assert_eq!(
            dec_500,
            FallbackDecision {
                should_fallback: true,
                cooldown_ms: TRANSIENT_COOLDOWN_MS,
                new_backoff_level: 0,
                request_scoped: false,
            }
        );
    }

    #[test]
    fn test_backoff_max_level_clamping() {
        let dec = check_fallback_error(429, "rate limit", BACKOFF_MAX_LEVEL, None);
        assert_eq!(dec.new_backoff_level, BACKOFF_MAX_LEVEL);
        assert_eq!(dec.cooldown_ms, BACKOFF_MAX_MS);
    }

    #[test]
    fn test_model_lock_keys() {
        assert_eq!(build_model_lock_key("gpt-4o"), "modelLock_gpt-4o");
        assert_eq!(get_model_lock_key(Some("gpt-4o")), "modelLock_gpt-4o");
        assert_eq!(get_model_lock_key(None), "modelLock___all");
        assert_eq!(get_model_lock_key(Some("")), "modelLock___all");
    }

    #[test]
    fn test_iso_parsing_and_model_lock_active() {
        assert!(!is_model_lock_active(None, 1000));
        assert!(!is_model_lock_active(Some(""), 1000));
        assert!(!is_model_lock_active(Some("not-a-date"), 1000));

        let _now_ms = 1_700_000_000_000i64; // arbitrary epoch ms
        let future_iso = "2026-11-07T12:00:00.000Z";
        let parsed_future = parse_iso_to_epoch_ms(future_iso).expect("parses future iso");
        assert!(parsed_future > 1_700_000_000_000i64);

        // Check active when expiry > now
        assert!(is_model_lock_active(Some(future_iso), parsed_future - 1000));
        // Check inactive when expiry <= now
        assert!(!is_model_lock_active(Some(future_iso), parsed_future));
        assert!(!is_model_lock_active(Some(future_iso), parsed_future + 1000));

        // Timezone offsets
        let utc_iso = "2026-11-07T12:00:00Z";
        let tz_ahead = "2026-11-07T14:00:00+02:00";
        let tz_behind = "2026-11-07T07:00:00-05:00";
        assert_eq!(parse_iso_to_epoch_ms(utc_iso), parse_iso_to_epoch_ms(tz_ahead));
        assert_eq!(parse_iso_to_epoch_ms(utc_iso), parse_iso_to_epoch_ms(tz_behind));
    }

    #[test]
    fn test_format_epoch_ms_to_iso8601_roundtrip() {
        for ms in [0i64, 1000, 1_700_000_000_000, 1_793_880_000_123] {
            let iso = format_epoch_ms_to_iso8601(ms);
            let parsed = parse_iso_to_epoch_ms(&iso).expect("parses back");
            assert_eq!(parsed, ms);
        }
    }
}
