//! Validated DNS hostnames routed to services.

use std::fmt;
use std::str::FromStr;

use crate::ValidationError;

/// A fully qualified domain name served by Caddy, such as `api.example.com`.
///
/// Hostnames are normalized to lowercase without a trailing dot. A single leading
/// wildcard label (`*.example.com`) is allowed. IP addresses and single-label names
/// (`localhost`) are rejected because they cannot obtain public certificates.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hostname(String);

impl Hostname {
    /// Validates, normalizes and wraps a hostname.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if `value` is not a valid DNS name.
    pub fn new(value: impl AsRef<str>) -> Result<Self, ValidationError> {
        let raw = value.as_ref();
        let normalized = raw.trim_end_matches('.').to_ascii_lowercase();
        let err = |reason: &str| Err(ValidationError::new("hostname", raw, reason));

        if normalized.is_empty() {
            return err("must not be empty");
        }
        if normalized.len() > 253 {
            return err("must be at most 253 characters");
        }
        let labels: Vec<&str> = normalized.split('.').collect();
        if labels.len() < 2 {
            return err("must contain at least two labels (e.g. example.com)");
        }
        for (i, label) in labels.iter().enumerate() {
            if i == 0 && *label == "*" {
                continue;
            }
            if label.is_empty() || label.len() > 63 {
                return err("every label must be 1 to 63 characters");
            }
            if !label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            {
                return err("labels may only contain letters, digits and '-'");
            }
            if label.starts_with('-') || label.ends_with('-') {
                return err("labels must not start or end with '-'");
            }
        }
        if labels
            .last()
            .is_some_and(|tld| tld.bytes().all(|b| b.is_ascii_digit()))
        {
            return err("IP addresses are not allowed");
        }
        Ok(Self(normalized))
    }

    /// Returns the hostname as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns `true` for wildcard hostnames (`*.example.com`).
    #[must_use]
    pub fn is_wildcard(&self) -> bool {
        self.0.starts_with("*.")
    }
}

impl fmt::Display for Hostname {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for Hostname {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_and_normalizes_hostnames() {
        assert_eq!(
            Hostname::new("Example.COM.").unwrap().as_str(),
            "example.com"
        );
        assert!(Hostname::new("api.my-app.example.co.uk").is_ok());
        assert!(Hostname::new("xn--nand-hqa.example").is_ok());
        let wildcard = Hostname::new("*.example.com").unwrap();
        assert!(wildcard.is_wildcard());
    }

    #[test]
    fn rejects_invalid_hostnames() {
        let too_long_label = format!("{}.com", "a".repeat(64));
        let too_long = format!("{}.com", "abcdefghi.".repeat(26));
        for bad in [
            "",
            "localhost",
            "exa mple.com",
            "-api.example.com",
            "api-.example.com",
            "api..example.com",
            "a.*.example.com",
            "api_v1.example.com",
            "10.0.0.1",
            too_long_label.as_str(),
            too_long.as_str(),
        ] {
            assert!(Hostname::new(bad).is_err(), "{bad:?} should be invalid");
        }
    }
}
