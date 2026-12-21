//! The system clock.

use std::time::{SystemTime, UNIX_EPOCH};

use zefir_domain::Timestamp;
use zefir_domain::ports::Clock;

/// A [`Clock`] reading the operating system's wall-clock time.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        // A clock before 1970 or beyond year 292 million is not a real concern;
        // saturate instead of panicking.
        let millis = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        Timestamp::from_millis(millis)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_plausible_time() {
        // 2024-01-01T00:00:00Z
        assert!(SystemClock.now().as_millis() > 1_704_067_200_000);
    }
}
