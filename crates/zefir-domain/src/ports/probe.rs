//! The readiness probe port (implemented with TCP connects and HTTP requests in
//! `zefir_adapters::probe`).

use std::net::IpAddr;
use std::num::NonZeroU16;

use async_trait::async_trait;

use crate::ProbeSpec;

/// Where to send a probe: a container address and port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProbeTarget {
    /// The container's address on a network the prober can reach.
    pub address: IpAddr,
    /// The container port.
    pub port: NonZeroU16,
}

/// The result of a single probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProbeOutcome {
    /// The target answered as expected.
    Healthy,
    /// The target did not answer, timed out or answered with an error.
    Unhealthy(String),
}

impl ProbeOutcome {
    /// Returns `true` for [`ProbeOutcome::Healthy`].
    #[must_use]
    pub const fn is_healthy(&self) -> bool {
        matches!(self, Self::Healthy)
    }
}

/// Sends one probe. Policies (thresholds, intervals, overall timeouts) belong to the
/// callers; implementations only honor [`ProbeSpec::timeout`] for a single attempt.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Prober: Send + Sync {
    /// Probes `target` once according to `spec`.
    async fn probe(&self, target: ProbeTarget, spec: &ProbeSpec) -> ProbeOutcome;
}
