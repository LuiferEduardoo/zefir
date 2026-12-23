//! Projects group related services and share an isolated Docker network.

use std::fmt;
use std::str::FromStr;

use crate::{ProjectId, ProjectName, Timestamp, ValidationError};

/// Maximum length of a [`DisplayName`], in characters.
pub const MAX_DISPLAY_NAME_LEN: usize = 64;

/// A human-friendly label for a [`Project`] (for example `Online Shop`).
///
/// Unlike the [`ProjectName`] slug it can be changed at any time: it is only
/// shown to people and never used in container, network or route names. It is
/// stored trimmed, is 1 to [`MAX_DISPLAY_NAME_LEN`] characters long and contains
/// no control characters (newlines, tabs, escape sequences…).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DisplayName(String);

impl DisplayName {
    /// Trims, validates and wraps a display name.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if the trimmed value is empty, longer than
    /// [`MAX_DISPLAY_NAME_LEN`] characters or contains a control character.
    pub fn new(value: impl AsRef<str>) -> Result<Self, ValidationError> {
        let raw = value.as_ref();
        let value = raw.trim();
        let err = |reason: &str| Err(ValidationError::new("display name", raw, reason));
        if value.is_empty() {
            return err("must not be empty");
        }
        if value.chars().count() > MAX_DISPLAY_NAME_LEN {
            return err("must be at most 64 characters");
        }
        if value.chars().any(char::is_control) {
            return err("must not contain control characters");
        }
        Ok(Self(value.to_owned()))
    }

    /// Returns the display name as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DisplayName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for DisplayName {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

impl AsRef<str> for DisplayName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A group of services (for example an API, a worker and its database).
///
/// Every project gets its own bridge network; services of different projects cannot
/// reach each other unless both are exposed through the edge proxy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Project {
    /// Identifier.
    pub id: ProjectId,
    /// Unique, immutable name, used in network and container names, webhook
    /// URLs and dashboard links.
    pub name: ProjectName,
    /// Optional label shown instead of the name; `None` shows the name.
    pub display_name: Option<DisplayName>,
    /// When `true`, the project network is created as `internal` (no egress to the
    /// internet). Exposed services still reach the outside through the edge network.
    pub internal_network: bool,
    /// Creation time.
    pub created_at: Timestamp,
}

impl Project {
    /// Creates a project with an ordinary (egress-enabled) network and no
    /// display name.
    #[must_use]
    pub fn new(id: ProjectId, name: ProjectName, created_at: Timestamp) -> Self {
        Self {
            id,
            name,
            display_name: None,
            internal_network: false,
            created_at,
        }
    }

    /// The label to show people: the display name, or the name when there is
    /// none.
    #[must_use]
    pub fn label(&self) -> &str {
        self.display_name
            .as_ref()
            .map_or(self.name.as_str(), DisplayName::as_str)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names_are_trimmed() {
        let name = DisplayName::new("  Online Shop \t").unwrap();
        assert_eq!(name.as_str(), "Online Shop");
    }

    #[test]
    fn accepts_unicode_and_punctuation() {
        for ok in ["Tienda en línea", "API & Workers (prod)", "日本語", "a"] {
            assert!(DisplayName::new(ok).is_ok(), "{ok:?} should be valid");
        }
    }

    #[test]
    fn counts_characters_not_bytes() {
        assert!(DisplayName::new("ñ".repeat(64)).is_ok());
        let err = DisplayName::new("ñ".repeat(65)).unwrap_err();
        assert_eq!(err.reason, "must be at most 64 characters");
    }

    #[test]
    fn rejects_empty_and_blank() {
        for bad in ["", "   ", "\t\n"] {
            let err = DisplayName::new(bad).unwrap_err();
            assert_eq!(err.kind, "display name");
            assert_eq!(err.reason, "must not be empty");
        }
    }

    #[test]
    fn rejects_control_characters() {
        for bad in ["Shop\nAdmin", "Shop\u{1b}[31m", "Tab\there", "nul\0"] {
            let err = DisplayName::new(bad).unwrap_err();
            assert_eq!(err.reason, "must not contain control characters", "{bad:?}");
        }
    }

    #[test]
    fn label_falls_back_to_the_name() {
        let mut project = Project::new(
            ProjectId::generate(),
            ProjectName::new("shop").unwrap(),
            Timestamp::from_millis(0),
        );
        assert_eq!(project.label(), "shop");
        project.display_name = Some(DisplayName::new("Online Shop").unwrap());
        assert_eq!(project.label(), "Online Shop");
    }
}
