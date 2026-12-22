//! Time helpers: the current Unix time, human durations (`10m`, `1h30m`),
//! `--since` values, relative times ("3m ago") and UTC timestamps.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The current Unix time in milliseconds (0 if the clock is before 1970).
#[must_use]
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// Parses a human duration: one or more `<number><unit>` groups with units
/// `ms`, `s`, `m`, `h`, `d` (for example `90s`, `10m`, `1h30m`, `2d`).
///
/// # Errors
///
/// Returns a message when the string is empty, has no unit, an unknown unit,
/// or overflows.
pub fn parse_duration(s: &str) -> Result<Duration, String> {
    let bad = || format!("invalid duration {s:?}: use e.g. 30s, 10m, 1h30m, 2d");
    let s = s.trim();
    if s.is_empty() {
        return Err(bad());
    }
    let mut total: u64 = 0;
    let mut rest = s;
    while !rest.is_empty() {
        let digits = rest.find(|c: char| !c.is_ascii_digit()).ok_or_else(bad)?;
        if digits == 0 {
            return Err(bad());
        }
        let value: u64 = rest[..digits].parse().map_err(|_| bad())?;
        rest = &rest[digits..];
        let unit_len = rest
            .find(|c: char| c.is_ascii_digit())
            .unwrap_or(rest.len());
        let millis_per_unit: u64 = match &rest[..unit_len] {
            "ms" => 1,
            "s" => 1_000,
            "m" => 60_000,
            "h" => 3_600_000,
            "d" => 86_400_000,
            _ => return Err(bad()),
        };
        rest = &rest[unit_len..];
        total = value
            .checked_mul(millis_per_unit)
            .and_then(|v| total.checked_add(v))
            .ok_or_else(bad)?;
    }
    Ok(Duration::from_millis(total))
}

/// Parses a `--since` value into a Unix timestamp in milliseconds: either a
/// duration before `now_ms` (`10m`, `1h`) or an absolute timestamp in
/// milliseconds (digits only).
///
/// # Errors
///
/// Returns a message when the value is neither.
pub fn parse_since(s: &str, now_ms: i64) -> Result<i64, String> {
    let s = s.trim();
    if !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) {
        return s
            .parse::<i64>()
            .map_err(|_| format!("invalid timestamp {s:?}"));
    }
    let ago = parse_duration(s).map_err(|_| {
        format!("invalid --since {s:?}: use a duration (10m, 1h) or a Unix timestamp in ms")
    })?;
    let ago = i64::try_from(ago.as_millis()).unwrap_or(i64::MAX);
    Ok(now_ms.saturating_sub(ago).max(0))
}

/// Formats a millisecond span compactly: `850ms`, `42s`, `3m12s`, `2h5m`, `3d4h`.
#[must_use]
pub fn fmt_span(ms: i64) -> String {
    let ms = ms.max(0);
    if ms < 1_000 {
        return format!("{ms}ms");
    }
    let secs = ms / 1_000;
    match secs {
        0..60 => format!("{secs}s"),
        60..3_600 => format!("{}m{}s", secs / 60, secs % 60),
        3_600..86_400 => format!("{}h{}m", secs / 3_600, (secs % 3_600) / 60),
        _ => format!("{}d{}h", secs / 86_400, (secs % 86_400) / 3_600),
    }
}

/// Formats `at` relative to `now`: `just now`, `42s ago`, `3m ago`, `5h ago`,
/// `2d ago`, or `in 3m` for future times.
#[must_use]
pub fn fmt_ago(at: i64, now: i64) -> String {
    let diff = now - at;
    let (secs, future) = if diff < 0 {
        (-diff / 1_000, true)
    } else {
        (diff / 1_000, false)
    };
    let amount = match secs {
        0..5 => return "just now".to_owned(),
        5..60 => format!("{secs}s"),
        60..3_600 => format!("{}m", secs / 60),
        3_600..86_400 => format!("{}h", secs / 3_600),
        _ => format!("{}d", secs / 86_400),
    };
    if future {
        format!("in {amount}")
    } else {
        format!("{amount} ago")
    }
}

/// Formats an optional JSON timestamp relative to `now` (`-` when absent).
#[must_use]
pub fn fmt_ago_opt(at: Option<i64>, now: i64) -> String {
    at.map_or_else(|| "-".to_owned(), |at| fmt_ago(at, now))
}

/// Formats a Unix timestamp in milliseconds as an RFC 3339 UTC date-time with
/// seconds: `2026-01-01T00:00:00Z`.
#[must_use]
pub fn fmt_utc(ms: i64) -> String {
    let secs = ms.div_euclid(1_000);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

/// Formats the UTC time of day of a timestamp: `HH:MM:SS`.
#[must_use]
pub fn fmt_clock(ms: i64) -> String {
    let rem = ms.div_euclid(1_000).rem_euclid(86_400);
    format!(
        "{:02}:{:02}:{:02}",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

/// Converts days since 1970-01-01 into a (year, month, day) civil date
/// (Howard Hinnant's algorithm).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("30s").unwrap(), Duration::from_secs(30));
        assert_eq!(parse_duration("10m").unwrap(), Duration::from_secs(600));
        assert_eq!(parse_duration("1h30m").unwrap(), Duration::from_mins(90));
        assert_eq!(parse_duration("2d").unwrap(), Duration::from_hours(48));
        assert_eq!(parse_duration("250ms").unwrap(), Duration::from_millis(250));
        for bad in [
            "",
            "10",
            "m",
            "10x",
            "1h-",
            "-5m",
            "1.5h",
            "99999999999999999999d",
        ] {
            assert!(parse_duration(bad).is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn parses_since_as_duration_or_timestamp() {
        let now = 1_767_225_600_000;
        assert_eq!(parse_since("10m", now).unwrap(), now - 600_000);
        assert_eq!(
            parse_since("1767225000000", now).unwrap(),
            1_767_225_000_000
        );
        assert_eq!(parse_since("1000d", 5).unwrap(), 0);
        assert!(parse_since("yesterday", now).is_err());
    }

    #[test]
    fn formats_relative_times() {
        let now = 1_000_000_000;
        assert_eq!(fmt_ago(now, now), "just now");
        assert_eq!(fmt_ago(now - 42_000, now), "42s ago");
        assert_eq!(fmt_ago(now - 180_000, now), "3m ago");
        assert_eq!(fmt_ago(now - 5 * 3_600_000, now), "5h ago");
        assert_eq!(fmt_ago(now - 2 * 86_400_000, now), "2d ago");
        assert_eq!(fmt_ago(now + 180_000, now), "in 3m");
        assert_eq!(fmt_ago_opt(None, now), "-");
    }

    #[test]
    fn formats_spans() {
        assert_eq!(fmt_span(850), "850ms");
        assert_eq!(fmt_span(42_000), "42s");
        assert_eq!(fmt_span(192_000), "3m12s");
        assert_eq!(fmt_span(7_500_000), "2h5m");
        assert_eq!(fmt_span(273_600_000), "3d4h");
    }

    #[test]
    fn formats_utc_timestamps() {
        assert_eq!(fmt_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(fmt_utc(1_767_225_600_000), "2026-01-01T00:00:00Z");
        assert_eq!(fmt_utc(951_827_696_000), "2000-02-29T12:34:56Z");
        assert_eq!(fmt_clock(951_827_696_000), "12:34:56");
    }
}
