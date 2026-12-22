//! The external heartbeat: periodic pings to a dead man's switch.

use std::hash::{BuildHasher as _, Hasher as _};
use std::sync::Arc;
use std::time::Duration;

use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use zefir_domain::ports::HeartbeatPinger;

/// Pings an external URL (Healthchecks.io, a Cloudflare Worker...) every
/// `interval`, shifted by a random jitter of up to `jitter` in either direction
/// so many nodes do not ping in lockstep. When the pings stop (the node or Zefir
/// is down), the external service alerts.
#[derive(Clone)]
pub struct ExternalHeartbeat {
    pinger: Arc<dyn HeartbeatPinger>,
    interval: Duration,
    jitter: Duration,
}

impl std::fmt::Debug for ExternalHeartbeat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExternalHeartbeat")
            .field("interval", &self.interval)
            .field("jitter", &self.jitter)
            .finish_non_exhaustive()
    }
}

/// A random value in `0..=max` (non-cryptographic: only spreads pings).
pub(crate) fn random_up_to(max: u64) -> u64 {
    if max == 0 {
        return 0;
    }
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u64(max);
    hasher.finish() % (max + 1)
}

/// `interval` moved by up to `jitter` in either direction, never below 1 s.
#[must_use]
pub(crate) fn jittered(interval: Duration, jitter: Duration, random: u64) -> Duration {
    let jitter_ms = u64::try_from(jitter.as_millis()).unwrap_or(u64::MAX);
    let offset = Duration::from_millis(random % (jitter_ms.saturating_mul(2).saturating_add(1)));
    interval
        .saturating_add(offset)
        .saturating_sub(jitter)
        .max(Duration::from_secs(1))
}

impl ExternalHeartbeat {
    /// A heartbeat every `interval` ± `jitter`.
    #[must_use]
    pub fn new(pinger: Arc<dyn HeartbeatPinger>, interval: Duration, jitter: Duration) -> Self {
        Self {
            pinger,
            interval,
            jitter: jitter.min(interval / 2),
        }
    }

    /// Sends one ping; returns `true` on success. Failures are logged (without
    /// the URL, which usually embeds a secret).
    pub async fn ping_once(&self, failures: &mut u32) -> bool {
        match self.pinger.ping().await {
            Ok(()) => {
                if *failures > 0 {
                    info!(after = *failures, "external heartbeat delivered again");
                }
                *failures = 0;
                debug!("external heartbeat sent");
                true
            }
            Err(err) => {
                *failures = failures.saturating_add(1);
                warn!(error = %err, consecutive_failures = *failures, "external heartbeat failed");
                false
            }
        }
    }

    /// Pings until `cancel` (the first ping is immediate).
    pub async fn run(self, cancel: CancellationToken) {
        let mut failures = 0;
        loop {
            self.ping_once(&mut failures).await;
            let jitter_ms = u64::try_from(self.jitter.as_millis()).unwrap_or(0);
            let wait = jittered(self.interval, self.jitter, random_up_to(jitter_ms * 2));
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
        }
    }
}
