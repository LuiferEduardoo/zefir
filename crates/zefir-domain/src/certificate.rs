//! Lifetimes of the certificates the internal CA issues to nodes, and when a
//! node renews its certificate.

use std::time::Duration;

use crate::{Timestamp, ValidationError};

/// The validity period of a certificate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Validity {
    /// The certificate is not valid before this time.
    pub not_before: Timestamp,
    /// The certificate is not valid from this time on.
    pub not_after: Timestamp,
}

impl Validity {
    /// Returns `true` if a certificate with this validity is valid at `now`.
    #[must_use]
    pub fn contains(&self, now: Timestamp) -> bool {
        self.not_before <= now && now < self.not_after
    }

    /// When the certificate should be renewed: after two thirds of its
    /// lifetime, so a node that cannot reach the Control Plane then still has
    /// a third of it (10 days for a 30-day certificate) to retry.
    #[must_use]
    pub fn renew_at(&self) -> Timestamp {
        let lifetime = self.not_after.duration_since(self.not_before);
        self.not_before.saturating_add(lifetime * 2 / 3)
    }

    /// Returns `true` if the certificate is due for renewal at `now`.
    #[must_use]
    pub fn needs_renewal(&self, now: Timestamp) -> bool {
        now >= self.renew_at()
    }
}

/// How long the certificates the internal CA issues to nodes live.
///
/// A certificate starts [`Self::CLOCK_SKEW`] before it is issued, so a node
/// whose clock is slightly behind the Control Plane's accepts it at once, and
/// ends [`Self::lifetime`] after it is issued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CertificatePolicy {
    lifetime: Duration,
}

impl Default for CertificatePolicy {
    fn default() -> Self {
        Self {
            lifetime: Self::DEFAULT_LIFETIME,
        }
    }
}

impl CertificatePolicy {
    /// The default lifetime of a node certificate: 30 days.
    pub const DEFAULT_LIFETIME: Duration = Duration::from_hours(30 * 24);
    /// The shortest lifetime a policy accepts.
    pub const MIN_LIFETIME: Duration = Duration::from_hours(1);
    /// How far a certificate's start is backdated.
    pub const CLOCK_SKEW: Duration = Duration::from_mins(5);

    /// A policy issuing certificates that live `lifetime`.
    ///
    /// # Errors
    ///
    /// A [`ValidationError`] if `lifetime` is shorter than
    /// [`Self::MIN_LIFETIME`].
    pub fn new(lifetime: Duration) -> Result<Self, ValidationError> {
        if lifetime < Self::MIN_LIFETIME {
            return Err(ValidationError::new(
                "certificate lifetime",
                format!("{}s", lifetime.as_secs()),
                "must be at least 1 hour",
            ));
        }
        Ok(Self { lifetime })
    }

    /// How long an issued certificate lives.
    #[must_use]
    pub const fn lifetime(&self) -> Duration {
        self.lifetime
    }

    /// The validity of a certificate issued at `now`.
    #[must_use]
    pub fn validity(&self, now: Timestamp) -> Validity {
        Validity {
            not_before: now.saturating_sub(Self::CLOCK_SKEW),
            not_after: now.saturating_add(self.lifetime),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::{Clock as _, ManualClock};

    const DAY: Duration = Duration::from_hours(24);

    #[test]
    fn node_certificates_live_thirty_days_and_start_a_little_early() {
        let now = Timestamp::from_millis(1_700_000_000_000);
        let validity = CertificatePolicy::default().validity(now);
        assert_eq!(validity.not_after, now.saturating_add(30 * DAY));
        assert_eq!(
            validity.not_before,
            now.saturating_sub(Duration::from_secs(300))
        );
        assert!(validity.contains(now));
        assert!(validity.contains(validity.not_before));
        assert!(!validity.contains(validity.not_after));
    }

    #[test]
    fn renewal_is_due_after_two_thirds_of_the_lifetime() {
        let clock = ManualClock::new(Timestamp::from_millis(0));
        let validity = Validity {
            not_before: clock.now(),
            not_after: clock.now().saturating_add(30 * DAY),
        };
        assert_eq!(validity.renew_at(), clock.now().saturating_add(20 * DAY));

        clock.advance((20 * DAY).saturating_sub(Duration::from_millis(1)));
        assert!(!validity.needs_renewal(clock.now()));
        clock.advance(Duration::from_millis(1));
        assert!(validity.needs_renewal(clock.now()));
        clock.advance(20 * DAY);
        assert!(validity.needs_renewal(clock.now()), "and stays due");
    }

    #[test]
    fn the_lifetime_has_a_floor() {
        assert!(CertificatePolicy::new(Duration::from_secs(3_599)).is_err());
        assert_eq!(
            CertificatePolicy::new(DAY).unwrap().lifetime(),
            DAY,
            "a short lifetime for tests and cautious operators"
        );
    }
}
