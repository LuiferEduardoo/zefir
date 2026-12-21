//! Health probe specifications.

use std::num::{NonZeroU16, NonZeroU32};
use std::time::Duration;

use crate::ValidationError;

/// What a probe checks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeKind {
    /// An HTTP `GET` on `path` must answer with a 2xx or 3xx status.
    Http {
        /// Request path, starting with `/`.
        path: String,
    },
    /// A TCP connection must be accepted.
    Tcp,
}

/// How to decide whether a service instance is healthy.
///
/// Used for deploy readiness (M2) and continuous health checks (M3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeSpec {
    /// What to check.
    pub kind: ProbeKind,
    /// Container port to probe; defaults to the service's public port.
    pub port: Option<NonZeroU16>,
    /// Time between two probes.
    pub interval: Duration,
    /// Per-probe timeout; must be shorter than `interval`.
    pub timeout: Duration,
    /// Consecutive successes needed to become healthy.
    pub healthy_threshold: NonZeroU32,
    /// Consecutive failures needed to become unhealthy.
    pub unhealthy_threshold: NonZeroU32,
}

impl ProbeSpec {
    /// Default number of consecutive results needed to change state.
    pub const DEFAULT_THRESHOLD: NonZeroU32 = NonZeroU32::MIN.saturating_add(2);

    /// An HTTP probe on `path` with default timings (every 5s, 2s timeout, 3/3).
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if `path` does not start with `/`.
    pub fn http(path: impl Into<String>) -> Result<Self, ValidationError> {
        let spec = Self {
            kind: ProbeKind::Http { path: path.into() },
            ..Self::tcp()
        };
        spec.validate()?;
        Ok(spec)
    }

    /// A TCP probe with default timings (every 5s, 2s timeout, 3/3).
    #[must_use]
    pub fn tcp() -> Self {
        Self {
            kind: ProbeKind::Tcp,
            port: None,
            interval: Duration::from_secs(5),
            timeout: Duration::from_secs(2),
            healthy_threshold: Self::DEFAULT_THRESHOLD,
            unhealthy_threshold: Self::DEFAULT_THRESHOLD,
        }
    }

    /// Checks the probe's internal consistency.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if the path is malformed or the timings are
    /// inconsistent.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if let ProbeKind::Http { path } = &self.kind
            && (!path.starts_with('/') || path.chars().any(char::is_whitespace))
        {
            return Err(ValidationError::new(
                "probe path",
                path,
                "must start with '/' and contain no whitespace",
            ));
        }
        if self.timeout.is_zero() || self.timeout >= self.interval {
            return Err(ValidationError::new(
                "probe timing",
                format!("timeout={:?} interval={:?}", self.timeout, self.interval),
                "timeout must be non-zero and shorter than the interval",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_are_valid() {
        assert!(ProbeSpec::tcp().validate().is_ok());
        let http = ProbeSpec::http("/healthz").unwrap();
        assert_eq!(http.healthy_threshold.get(), 3);
    }

    #[test]
    fn rejects_bad_paths_and_timings() {
        assert!(ProbeSpec::http("healthz").is_err());
        assert!(ProbeSpec::http("/a b").is_err());
        let mut spec = ProbeSpec::tcp();
        spec.timeout = spec.interval;
        assert!(spec.validate().is_err());
        spec.timeout = Duration::ZERO;
        assert!(spec.validate().is_err());
    }
}
