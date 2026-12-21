//! Container image references.

use std::fmt;
use std::str::FromStr;

use crate::ValidationError;

/// A container image reference: `[registry/]repository[:tag][@digest]`.
///
/// Validation is deliberately shallow (the container runtime is the final judge), but
/// it rejects obviously malformed input such as whitespace, empty components or a
/// malformed digest.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ImageRef(String);

impl ImageRef {
    /// Validates and wraps an image reference.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if `value` is not a plausible image reference.
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        let err = |reason: &str| Err(ValidationError::new("image reference", &value, reason));

        if value.is_empty() || value.len() > 512 {
            return err("must be 1 to 512 characters");
        }
        if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return err("must not contain whitespace");
        }
        let (name, digest) = match value.split_once('@') {
            Some((name, digest)) => (name, Some(digest)),
            None => (value.as_str(), None),
        };
        if let Some(digest) = digest {
            let valid = digest.split_once(':').is_some_and(|(algo, hex)| {
                !algo.is_empty()
                    && !hex.is_empty()
                    && algo.bytes().all(|b| b.is_ascii_alphanumeric())
                    && hex.bytes().all(|b| b.is_ascii_hexdigit())
            });
            if !valid {
                return err("digest must look like `sha256:<hex>`");
            }
        }
        if name.is_empty() || name.starts_with(['-', ':', '/']) || name.ends_with([':', '/']) {
            return err("repository name is malformed");
        }
        if name.split('/').any(str::is_empty) {
            return err("repository path has an empty component");
        }
        Ok(Self(value))
    }

    /// Returns the reference as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns `true` if the reference pins a content digest (`@sha256:...`).
    #[must_use]
    pub fn has_digest(&self) -> bool {
        self.0.contains('@')
    }
}

impl fmt::Display for ImageRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ImageRef {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_common_references() {
        for ok in [
            "nginx",
            "traefik/whoami:v1.10",
            "ghcr.io/acme/api:1.2.3",
            "localhost:5000/app",
            "postgres@sha256:0123abcd",
            "registry.example.com:443/team/app:latest@sha256:deadbeef",
        ] {
            assert!(ImageRef::new(ok).is_ok(), "{ok} should be valid");
        }
        assert!(ImageRef::new("a@sha256:00").unwrap().has_digest());
    }

    #[test]
    fn rejects_malformed_references() {
        for bad in [
            "",
            "my image",
            "-nginx",
            ":latest",
            "nginx:",
            "team//app",
            "app@",
            "app@sha256",
            "app@sha256:xyz",
        ] {
            assert!(ImageRef::new(bad).is_err(), "{bad:?} should be invalid");
        }
    }
}
