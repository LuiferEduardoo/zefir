//! Validated names (slugs) used to build Docker, network and Caddy identifiers.

use std::fmt;
use std::str::FromStr;

use crate::ValidationError;

/// Maximum length of a slug.
///
/// Names end up inside DNS labels (container names resolved by Docker's embedded DNS,
/// which are limited to 63 characters), so they are kept short:
/// `zefir-<project>--<service>-<release>` must still fit in a label.
pub const MAX_SLUG_LEN: usize = 20;

/// Checks the slug rules shared by every name type.
///
/// A slug is 1 to [`MAX_SLUG_LEN`] characters of lowercase ASCII letters, digits and
/// single hyphens; it starts with a letter and ends with a letter or digit. A double
/// hyphen (`--`) is reserved as a separator in generated resource names.
fn validate_slug(kind: &'static str, value: &str) -> Result<(), ValidationError> {
    let err = |reason: &str| Err(ValidationError::new(kind, value, reason));
    if value.is_empty() {
        return err("must not be empty");
    }
    if value.len() > MAX_SLUG_LEN {
        return err("must be at most 20 characters");
    }
    if !value
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    {
        return err("only lowercase letters, digits and '-' are allowed");
    }
    if !value.starts_with(|c: char| c.is_ascii_lowercase()) {
        return err("must start with a lowercase letter");
    }
    if value.ends_with('-') {
        return err("must not end with '-'");
    }
    if value.contains("--") {
        return err("must not contain '--'");
    }
    Ok(())
}

macro_rules! define_slug {
    ($(#[$meta:meta])* $name:ident, $kind:literal) => {
        $(#[$meta])*
        #[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(String);

        impl $name {
            /// Validates and wraps a name.
            ///
            /// # Errors
            ///
            /// Returns a [`ValidationError`] if `value` is not a valid slug.
            pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
                let value = value.into();
                validate_slug($kind, &value)?;
                Ok(Self(value))
            }

            /// Returns the name as a string slice.
            #[must_use]
            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = ValidationError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                Self::new(s)
            }
        }

        impl AsRef<str> for $name {
            fn as_ref(&self) -> &str {
                &self.0
            }
        }
    };
}

define_slug!(
    /// Name of a [`crate::Project`], unique per Control Plane.
    ProjectName,
    "project name"
);
define_slug!(
    /// Name of a [`crate::Service`], unique within its project.
    ServiceName,
    "service name"
);
define_slug!(
    /// Name of a [`crate::Node`], unique per Control Plane.
    NodeName,
    "node name"
);
define_slug!(
    /// A tag attached to a [`crate::Node`] (for example `prod` or `arm64`).
    NodeTag,
    "node tag"
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_slugs() {
        for ok in [
            "a",
            "api",
            "my-app",
            "app2",
            "a1-b2-c3",
            "abcdefghij0123456789",
        ] {
            assert!(ServiceName::new(ok).is_ok(), "{ok} should be valid");
        }
    }

    #[test]
    fn rejects_invalid_slugs() {
        for bad in [
            "",
            "API",
            "1app",
            "-app",
            "app-",
            "my--app",
            "my_app",
            "my.app",
            "my app",
            "ñandú",
            "abcdefghij0123456789x",
        ] {
            assert!(ProjectName::new(bad).is_err(), "{bad:?} should be invalid");
        }
    }

    #[test]
    fn error_names_the_kind_and_value() {
        let err = NodeName::new("Bad").unwrap_err();
        assert_eq!(err.kind, "node name");
        assert_eq!(err.value, "Bad");
    }
}
