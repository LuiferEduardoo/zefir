//! Rollouts: one deploy of a release to every node a service is placed on, one
//! [`Deployment`](crate::Deployment) per node.

use std::fmt;
use std::str::FromStr;

use crate::{DeploymentStatus, ValidationError};

/// The state of a rollout, aggregated from its deployments
/// ([`Self::aggregate`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RolloutStatus {
    /// At least one deployment is still in progress.
    Running,
    /// Every deployment succeeded.
    Succeeded,
    /// Every deployment finished; some succeeded and some failed (for example
    /// a node was offline, decision 3 of plan 0002).
    Partial,
    /// Every deployment failed (or the rollout has none).
    Failed,
}

impl RolloutStatus {
    /// Every status.
    pub const ALL: [Self; 4] = [Self::Running, Self::Succeeded, Self::Partial, Self::Failed];

    /// The status of a rollout whose deployments are in `statuses`: running
    /// while any of them is active, otherwise succeeded, failed or partial
    /// depending on how they finished. A rollout without deployments has
    /// rolled nothing out: it is failed.
    #[must_use]
    pub fn aggregate(statuses: impl IntoIterator<Item = DeploymentStatus>) -> Self {
        let (mut succeeded, mut failed) = (false, false);
        for status in statuses {
            match status {
                DeploymentStatus::Succeeded => succeeded = true,
                DeploymentStatus::Failed => failed = true,
                _ => return Self::Running,
            }
        }
        match (succeeded, failed) {
            (true, false) => Self::Succeeded,
            (true, true) => Self::Partial,
            (false, _) => Self::Failed,
        }
    }

    /// Stable string form, used by the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Partial => "partial",
            Self::Failed => "failed",
        }
    }

    /// Returns `true` once no deployment of the rollout can change.
    #[must_use]
    pub const fn is_finished(self) -> bool {
        !matches!(self, Self::Running)
    }
}

impl fmt::Display for RolloutStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for RolloutStatus {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == s)
            .ok_or_else(|| {
                ValidationError::new(
                    "rollout status",
                    s,
                    "expected running, succeeded, partial or failed",
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use DeploymentStatus as D;

    #[test]
    fn status_round_trips_through_strings() {
        for status in RolloutStatus::ALL {
            assert_eq!(status.as_str().parse::<RolloutStatus>().unwrap(), status);
            assert_eq!(status.to_string(), status.as_str());
        }
        assert!("done".parse::<RolloutStatus>().is_err());
    }

    #[test]
    fn aggregates_finished_deployments() {
        use RolloutStatus as R;
        assert_eq!(R::aggregate([D::Succeeded, D::Succeeded]), R::Succeeded);
        assert_eq!(R::aggregate([D::Failed, D::Failed]), R::Failed);
        assert_eq!(R::aggregate([D::Succeeded, D::Failed]), R::Partial);
        assert_eq!(R::aggregate([D::Succeeded]), R::Succeeded);
        assert_eq!(R::aggregate([]), R::Failed);
    }

    #[test]
    fn any_active_deployment_keeps_the_rollout_running() {
        use RolloutStatus as R;
        for active in D::ALL.into_iter().filter(|s| s.is_active()) {
            assert_eq!(R::aggregate([D::Succeeded, active, D::Failed]), R::Running);
            assert_eq!(R::aggregate([active]), R::Running);
        }
        assert!(!R::Running.is_finished());
        assert!(R::Partial.is_finished());
    }

    proptest! {
        #[test]
        fn aggregation_follows_its_definition(
            statuses in prop::collection::vec(prop::sample::select(D::ALL.to_vec()), 0..8),
        ) {
            let status = RolloutStatus::aggregate(statuses.iter().copied());
            let active = statuses.iter().any(|s| s.is_active());
            let succeeded = statuses.contains(&D::Succeeded);
            let failed = statuses.contains(&D::Failed);
            let expected = if active {
                RolloutStatus::Running
            } else if succeeded && failed {
                RolloutStatus::Partial
            } else if succeeded {
                RolloutStatus::Succeeded
            } else {
                RolloutStatus::Failed
            };
            prop_assert_eq!(status, expected);
            // The order of the deployments does not matter.
            let mut reversed = statuses.clone();
            reversed.reverse();
            prop_assert_eq!(RolloutStatus::aggregate(reversed), status);
        }
    }
}
