//! Reading single values: what YAML would do to them, durations, commands and
//! ports.

use std::iter::Peekable;
use std::str::Chars;

/// Whether Compose would turn an unquoted value into something that is written
/// differently: `0755` becomes `493`, `1.10` becomes `1.1`, a date a timestamp.
pub(super) fn is_rewritten(text: &str) -> bool {
    let text = text.trim();
    if matches!(text, "True" | "TRUE" | "False" | "FALSE") {
        return true;
    }
    if is_date(text) {
        return true;
    }
    let plain = text.replace('_', "");
    let unsigned = plain.strip_prefix(['-', '+']).unwrap_or(&plain);
    let lower = unsigned.to_ascii_lowercase();
    if matches!(lower.as_str(), ".inf" | ".nan") {
        return true;
    }
    for (prefix, radix) in [("0x", 16), ("0o", 8), ("0b", 2)] {
        if let Some(digits) = lower.strip_prefix(prefix) {
            return !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix));
        }
    }
    let numeric =
        lower.starts_with(|c: char| c.is_ascii_digit() || c == '.') && plain.parse::<f64>().is_ok();
    numeric && !is_canonical_number(text)
}

/// Whether a number is printed exactly as it was written.
fn is_canonical_number(text: &str) -> bool {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (whole, fraction) = match unsigned.split_once('.') {
        Some((whole, fraction)) => (whole, Some(fraction)),
        None => (unsigned, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let whole_ok = digits(whole) && (whole == "0" || !whole.starts_with('0'));
    match fraction {
        None => whole_ok && whole.len() <= 18 && text != "-0",
        Some(fraction) => {
            whole_ok
                && digits(fraction)
                && !fraction.ends_with('0')
                // Very small and very long numbers get an exponent or lose digits.
                && (whole != "0" || !fraction.starts_with("0000"))
                && whole.len() + fraction.len() <= 15
        }
    }
}

/// `2026-12-28`, alone or followed by a time.
fn is_date(text: &str) -> bool {
    let (date, time) = match text.find(['T', 't', ' ']) {
        Some(at) => (&text[..at], text[at + 1..].trim_start()),
        None => (text, "0"),
    };
    let parts: Vec<&str> = date.split('-').collect();
    let number = |part: &str, len: std::ops::RangeInclusive<usize>| {
        len.contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit())
    };
    matches!(parts[..], [y, m, d] if number(y, 4..=4) && number(m, 1..=2) && number(d, 1..=2))
        && time.starts_with(|c: char| c.is_ascii_digit())
}

/// A Compose duration (`1m30s`) in whole seconds, rounded up.
pub(super) fn duration_secs(text: &str) -> Option<u64> {
    let mut rest = text;
    let mut total = 0.0_f64;
    if rest.is_empty() {
        return None;
    }
    while !rest.is_empty() {
        let unit_at = rest.find(|c: char| !(c.is_ascii_digit() || c == '.'))?;
        let amount: f64 = rest[..unit_at].parse().ok()?;
        rest = &rest[unit_at..];
        let unit_len = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        total += amount
            * match &rest[..unit_len] {
                "h" => 3600.0,
                "m" => 60.0,
                "s" => 1.0,
                "ms" => 1e-3,
                "us" | "µs" => 1e-6,
                "ns" => 1e-9,
                _ => return None,
            };
        rest = &rest[unit_len..];
    }
    // The cast is exact below the bound; the caller refuses far smaller values.
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (total <= 1e9).then(|| total.ceil() as u64)
}

/// Splits a command as Compose does. `None` if a quote is not closed or it uses
/// shell syntax, which Compose would silently cut off.
pub(super) fn split_command(text: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            ' ' | '\t' | '\r' | '\n' => words.extend(word.take()),
            ';' | '|' | '&' | '<' | '>' | '(' | ')' => return None,
            '\'' | '"' => quoted(&mut chars, c, word.get_or_insert_default())?,
            '\\' => word.get_or_insert_default().push(chars.next()?),
            c => word.get_or_insert_default().push(c),
        }
    }
    words.extend(word);
    Some(words)
}

fn quoted(chars: &mut Peekable<Chars<'_>>, quote: char, word: &mut String) -> Option<()> {
    loop {
        match chars.next()? {
            c if c == quote => return Some(()),
            '\\' if quote == '"' => word.push(chars.next()?),
            c => word.push(c),
        }
    }
}

/// The most ports a range may stand for.
const MAX_RANGE: u16 = 100;

/// The container side of a port in the short syntax: `[[ip:]host:]port[/protocol]`.
/// Returns the ports and whether they are TCP.
pub(super) fn short_port(text: &str) -> Option<(Vec<u16>, bool)> {
    let (address, protocol) = text.split_once('/').unwrap_or((text, "tcp"));
    let (host, container) = match address.rsplit_once(':') {
        Some((host, container)) => (Some(host), container),
        None => (None, address),
    };
    if let Some(host) = host {
        // `ip:host`, `[::1]:host`, `ip:` or just `host`.
        let published = host.rsplit_once(':').map_or(host, |(_, port)| port);
        if !published.is_empty() {
            port_range(published, u16::MAX)?;
        }
    }
    Some((port_range(container, MAX_RANGE)?, is_tcp(protocol)?))
}

/// Whether a protocol is TCP; `None` if there is no such protocol.
pub(super) fn is_tcp(protocol: &str) -> Option<bool> {
    match protocol.to_ascii_lowercase().as_str() {
        "tcp" => Some(true),
        "udp" | "sctp" => Some(false),
        _ => None,
    }
}

/// `80` or `80-82`.
fn port_range(text: &str, max: u16) -> Option<Vec<u16>> {
    let (from, to) = text.split_once('-').unwrap_or((text, text));
    let from: u16 = from.parse().ok().filter(|p| *p > 0)?;
    let to: u16 = to.parse().ok()?;
    if to < from {
        return None;
    }
    // A long published range is valid but is not expanded.
    Some((from..=to).take(usize::from(max.min(MAX_RANGE))).collect())
}

/// Whether `text` reaches a service called `name`: `//db:`, `@db/`, `db:5432`, or
/// the whole value of a variable that holds an address. Any other occurrence is
/// not enough: a database user can be called like a service.
pub(super) fn uses_host(key: Option<&str>, text: &str, name: &str) -> bool {
    let holds_address = key.is_some_and(|key| {
        let key = key.to_ascii_uppercase();
        ["HOST", "HOSTNAME", "SERVER", "ADDR"]
            .iter()
            .any(|end| key.ends_with(end))
    });
    if name.is_empty() {
        return false;
    }
    if holds_address && text == name {
        return true;
    }
    let in_name = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.');
    text.match_indices(name).any(|(at, _)| {
        let (before, after) = (&text[..at], &text[at + name.len()..]);
        if before.ends_with(in_name) || after.starts_with(in_name) {
            return false;
        }
        before.ends_with("//")
            || before.ends_with('@')
            || after
                .strip_prefix(':')
                .is_some_and(|port| port.starts_with(|c: char| c.is_ascii_digit()))
    })
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn values_compose_would_rewrite_are_recognised() {
        for text in [
            "0755",
            "1.10",
            "1e3",
            "2026-12-28",
            "2026-12-28 10:00:00",
            "2026-1-2T03:04:05Z",
            "0x1f",
            "0o7",
            "1_000",
            "+5",
            ".5",
            "5.",
            "-0",
            ".inf",
            "-.INF",
            ".nan",
            "True",
            "FALSE",
            "08",
            "0.00001",
            "1234567890123456789012",
            "0.12345678901234567",
        ] {
            assert!(is_rewritten(text), "{text}");
        }
        for text in [
            "0",
            "8080",
            "-1",
            "1.5",
            "0.25",
            "true",
            "false",
            "yes",
            "on",
            "off",
            "1.2.3",
            "10.0.0.1",
            "1:30",
            "12h",
            "abc",
            "",
            "inf",
            "nan",
            "infinity",
            "2026-12-28-beta",
            "0xzz",
            "e3",
            "-",
            "_",
            "redis:7",
            "16-alpine",
        ] {
            assert!(!is_rewritten(text), "{text}");
        }
    }

    #[test]
    fn durations_are_rounded_up() {
        for (text, secs) in [
            ("10s", Some(10)),
            ("1m30s500ms", Some(91)),
            ("1.5h", Some(5400)),
            ("0s", Some(0)),
            ("1ns", Some(1)),
            ("10", None),
            ("", None),
            ("s", None),
            ("1d", None),
            ("1..5s", None),
            ("99999999999h", None),
        ] {
            assert_eq!(duration_secs(text), secs, "{text}");
        }
    }

    #[test]
    fn commands_split_as_in_docker_compose() {
        // Recorded from `docker compose config` 5.1.3.
        for (text, words) in [
            (
                r#"redis-server --x "a b" 'c d' $V"#,
                &["redis-server", "--x", "a b", "c d", "$V"][..],
            ),
            (
                r#"a\ b "c\"d" e'f g' "s x" #h"#,
                &["a b", "c\"d", "ef g", "s x", "#h"],
            ),
            ("a\nb \"c\nd\"\n", &["a", "b", "c\nd"]),
            ("a `b`", &["a", "`b`"]),
            ("a \"\" ''", &["a", "", ""]),
            (r#""a$\b\n" 'a\b'"#, &["a$bn", r"a\b"]),
            ("a\tb  ", &["a", "b"]),
            ("", &[]),
        ] {
            assert_eq!(split_command(text).unwrap(), words, "{text}");
        }
        // Compose stops at these without a word, or rejects them.
        for text in [
            "a ; b", "a|b", "a && b", "a > b", "a (b)", "a 'b", "a \"b", "a\\",
        ] {
            assert_eq!(split_command(text), None, "{text}");
        }
    }

    #[test]
    fn the_container_side_of_a_port_is_read() {
        for (text, ports, tcp) in [
            ("80", vec![80], true),
            ("8080:80", vec![80], true),
            ("127.0.0.1:8080:80", vec![80], true),
            ("127.0.0.1::80", vec![80], true),
            ("[::1]:6001:6001", vec![6001], true),
            ("::1:6:7", vec![7], true),
            ("53:53/udp", vec![53], false),
            ("8000-8002:80-82", vec![80, 81, 82], true),
            ("9000-9010:80/TCP", vec![80], true),
        ] {
            assert_eq!(short_port(text), Some((ports, tcp)), "{text}");
        }
        for text in [
            "",
            "a",
            "0",
            "80:",
            "x:80",
            "82-80",
            "70000",
            "80/x",
            "80:80:80/tcp/x",
        ] {
            assert_eq!(short_port(text), None, "{text}");
        }
        assert_eq!(short_port("1-65535").unwrap().0.len(), 100);
    }

    #[test]
    fn hosts_are_told_from_other_words() {
        for (key, text) in [
            ("DATABASE_URL", "postgres://u:p@db/app"),
            ("DATABASE_URL", "postgres://u:p@db:5432/app"),
            ("CACHE", "http://db"),
            ("PEERS", "a:1,db:9092"),
            ("DB_HOST", "db"),
            ("DB_HOST", "db:3306"),
            ("smtp_server", "db"),
        ] {
            assert!(uses_host(Some(key), text, "db"), "{key}={text}");
        }
        for (key, text) in [
            ("POSTGRES_USER", "db"),
            ("DATABASE_URL", "postgres://db_user:db@pg/db"),
            ("A", "admin@db.example"),
            ("A", "mydb:5432"),
            ("A", "db:latest"),
            ("A", "http://db-two:80"),
        ] {
            assert!(!uses_host(Some(key), text, "db"), "{key}={text}");
        }
        assert!(uses_host(None, "db:5432", "db"));
    }

    proptest! {
        #[test]
        fn readers_never_panic(text in "\\PC{0,24}") {
            let _ = is_rewritten(&text);
            let _ = duration_secs(&text);
            let _ = split_command(&text);
            let _ = short_port(&text);
            let _ = uses_host(Some("A_HOST"), &text, "db");
        }
    }
}
