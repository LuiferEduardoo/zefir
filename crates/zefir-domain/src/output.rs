//! The tail of a container's output attached to a failed deployment step
//! (a migration that exits non-zero, a candidate that never becomes ready).
//!
//! The output is user-controlled text that can echo anything the process saw,
//! including the service's secrets: every known secret value is replaced by
//! [`REDACTED`] before the text is stored, logged or sent anywhere.

/// What replaces a secret value in captured output.
pub const REDACTED: &str = "***";

/// Lines of output kept by default.
pub const OUTPUT_TAIL_LINES: usize = 50;

/// Bytes of output kept at most (after redaction).
pub const OUTPUT_TAIL_BYTES: usize = 8 * 1024;

/// Replaces every occurrence of each non-empty `secret` in `text` with
/// [`REDACTED`]. Longer secrets are replaced first, so a secret that contains a
/// shorter one is never left half-visible.
#[must_use]
pub fn redact<S: AsRef<str>>(text: &str, secrets: &[S]) -> String {
    let mut secrets: Vec<&str> = secrets
        .iter()
        .map(AsRef::as_ref)
        .filter(|s| !s.is_empty())
        .collect();
    secrets.sort_by_key(|s| std::cmp::Reverse(s.len()));
    secrets.dedup();
    let mut out = text.to_owned();
    for secret in secrets {
        if out.contains(secret) {
            out = out.replace(secret, REDACTED);
        }
    }
    out
}

/// Builds the redacted tail of some output lines: the last `max_lines` lines,
/// then as many whole lines from the end as fit in `max_bytes` (a single longer
/// line keeps its end, cut at a UTF-8 boundary). Line endings are normalized to
/// `\n`. `None` when there is no output at all.
///
/// Redaction runs on the joined text before truncation, so a secret spanning
/// two log chunks is still found and the cut can never expose part of one.
#[must_use]
pub fn output_tail<S: AsRef<str>>(
    lines: &[String],
    secrets: &[S],
    max_lines: usize,
    max_bytes: usize,
) -> Option<String> {
    let joined: String = lines
        .iter()
        .map(|l| l.trim_end_matches(['\r', '\n']))
        .collect::<Vec<_>>()
        .join("\n");
    let redacted = redact(&joined, secrets);
    let kept: Vec<&str> = redacted.split('\n').collect();
    let start = kept.len().saturating_sub(max_lines);
    let mut tail: Vec<&str> = Vec::new();
    let mut size = 0;
    for line in kept[start..].iter().rev() {
        let added = line.len() + usize::from(!tail.is_empty());
        if size + added > max_bytes {
            if tail.is_empty() {
                tail.push(cut_start(line, max_bytes));
            }
            break;
        }
        size += added;
        tail.push(line);
    }
    tail.reverse();
    let text = tail.join("\n");
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

/// The last at most `max_bytes` bytes of `line`, starting at a char boundary.
fn cut_start(line: &str, max_bytes: usize) -> &str {
    let mut start = line.len().saturating_sub(max_bytes);
    while !line.is_char_boundary(start) {
        start += 1;
    }
    &line[start..]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(ToOwned::to_owned).collect()
    }

    #[test]
    fn secrets_are_replaced_everywhere_longest_first() {
        let text = "url=postgres://app:hunter2@db/app pw=hunter2 key=hunter2-extra";
        assert_eq!(
            redact(text, &["hunter2", "hunter2-extra", ""]),
            "url=postgres://app:***@db/app pw=*** key=***"
        );
        assert_eq!(redact("nothing here", &["secret"]), "nothing here");
        assert_eq!(redact("abc", &[] as &[&str]), "abc");
    }

    #[test]
    fn multi_line_secrets_are_redacted_across_lines() {
        let pem = "-----BEGIN KEY-----\nAAAA\n-----END KEY-----";
        let out = output_tail(&lines(&format!("loading\n{pem}\ndone")), &[pem], 50, 8192).unwrap();
        assert_eq!(out, "loading\n***\ndone");
    }

    #[test]
    fn keeps_the_last_lines_and_bytes() {
        let many: Vec<String> = (1..=80).map(|i| format!("line {i}")).collect();
        let out = output_tail(&many, &[] as &[&str], 50, 8192).unwrap();
        assert!(out.starts_with("line 31\n"), "{out}");
        assert!(out.ends_with("line 80"));
        assert_eq!(out.lines().count(), 50);

        let out = output_tail(&many, &[] as &[&str], 50, 15).unwrap();
        assert_eq!(out, "line 79\nline 80");

        let long = vec!["é".repeat(10)];
        let out = output_tail(&long, &[] as &[&str], 50, 5).unwrap();
        assert_eq!(out, "éé", "cut at a char boundary");
    }

    #[test]
    fn redaction_happens_before_truncation() {
        let secret = "s3cr3t-value";
        let line = vec![format!("{}{secret}", "x".repeat(20))];
        let out = output_tail(&line, &[secret], 50, 6).unwrap();
        assert!(!out.contains("value") && !out.contains("s3cr3t"), "{out}");
    }

    #[test]
    fn empty_output_is_none_and_crlf_is_normalized() {
        assert_eq!(output_tail(&[], &[] as &[&str], 50, 8192), None);
        assert_eq!(output_tail(&lines("\n \n"), &[] as &[&str], 50, 8192), None);
        assert_eq!(
            output_tail(
                &["a\r\n".to_owned(), "b\n".to_owned()],
                &[] as &[&str],
                50,
                8192
            ),
            Some("a\nb".to_owned())
        );
    }
}
