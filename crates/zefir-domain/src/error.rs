//! Domain errors.

use std::borrow::Cow;

use thiserror::Error;

/// A value or an aggregate violates a domain rule.
///
/// Validation happens at construction time: once a value object (such as
/// [`crate::ServiceName`] or [`crate::Hostname`]) exists, it is valid.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("invalid {kind} `{value}`: {reason}")]
pub struct ValidationError {
    /// What was being validated (for example `"service name"`). Usually a
    /// literal; owned when the error was decoded from a remote agent's reply.
    pub kind: Cow<'static, str>,
    /// The offending input (never a secret value).
    pub value: String,
    /// Human-readable explanation of the violated rule.
    pub reason: String,
}

impl ValidationError {
    /// Builds a new validation error.
    #[must_use]
    pub fn new(
        kind: impl Into<Cow<'static, str>>,
        value: impl Into<String>,
        reason: impl Into<String>,
    ) -> Self {
        Self {
            kind: kind.into(),
            value: value.into(),
            reason: reason.into(),
        }
    }
}
