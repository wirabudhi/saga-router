//! Small time helpers (no date-time crate needed).

use std::time::{SystemTime, UNIX_EPOCH};

/// Milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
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


/// `YYYY-MM-DD` (UTC) for an epoch-millisecond time.
pub fn utc_day(ms: i64) -> String {
    let z = ms.div_euclid(86_400_000) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_days() {
        assert_eq!(utc_day(0), "1970-01-01");
        assert_eq!(utc_day(1_797_501_600_000), "2026-12-17");
        assert_eq!(utc_day(951_782_400_000), "2000-02-29");
        let ms = parse_iso_to_epoch_ms("2024-12-31T23:59:59Z").unwrap();
        assert_eq!(utc_day(ms), "2024-12-31");
    }

    #[test]
    fn parses_utc_offsets_and_fractions() {
        assert_eq!(parse_iso_to_epoch_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso_to_epoch_ms("1970-01-01T01:00:00+01:00"), Some(0));
        assert_eq!(parse_iso_to_epoch_ms("1970-01-01T00:00:01.5Z"), Some(1500));
        assert_eq!(parse_iso_to_epoch_ms("2026-12-17T10:00:00Z"), Some(1_797_501_600_000));
        assert_eq!(parse_iso_to_epoch_ms("nope"), None);
    }
}
