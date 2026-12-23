//! Releases (immutable image versions of a service) and deployments (attempts to roll
//! a release out).

use std::fmt;
use std::str::FromStr;

use crate::{
    DeploymentId, ImageRef, NodeId, ReleaseId, RolloutId, ServiceId, Timestamp, ValidationError,
};

/// An immutable, deployable version of a service.
///
/// A release is recorded when a deployment is queued; it becomes a *deployed*
/// release (and a rollback target) once a deployment of it cuts traffic over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Identifier.
    pub id: ReleaseId,
    /// The service this release belongs to.
    pub service_id: ServiceId,
    /// The image reference that was requested (tag or digest).
    pub image: ImageRef,
    /// The registry digest the image resolved to when it was pulled
    /// (`repository@sha256:…`), if it came from a registry. Rollbacks deploy this
    /// digest so they get exactly the bytes that ran before.
    pub digest: Option<ImageRef>,
    /// Creation time.
    pub created_at: Timestamp,
    /// When a deployment of this release cut traffic over.
    pub deployed_at: Option<Timestamp>,
}

impl Release {
    /// Default number of deployed releases kept per service as rollback targets
    /// (their images are never pruned).
    pub const DEFAULT_RETAINED: usize = 5;

    /// A new, not yet deployed release.
    #[must_use]
    pub fn new(
        id: ReleaseId,
        service_id: ServiceId,
        image: ImageRef,
        created_at: Timestamp,
    ) -> Self {
        Self {
            id,
            service_id,
            image,
            digest: None,
            created_at,
            deployed_at: None,
        }
    }

    /// The most precise reference to run this release: the digest when known,
    /// otherwise the requested image.
    #[must_use]
    pub fn pinned_image(&self) -> &ImageRef {
        self.digest.as_ref().unwrap_or(&self.image)
    }
}

/// A progress record of a deployment, one per state change (plus informational
/// messages).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeploymentEvent {
    /// The deployment.
    pub deployment_id: DeploymentId,
    /// The state the deployment was in when the event happened.
    pub status: DeploymentStatus,
    /// Human-readable details (never secret values).
    pub message: String,
    /// The tail of a container's output, when the step that failed ran one (a
    /// migration, a candidate that never became ready), with the service's
    /// secret values redacted (see [`crate::output`]).
    pub output: Option<String>,
    /// When it happened.
    pub at: Timestamp,
}

/// The state of a deployment. Transitions are implemented with blue-green deploys
/// (milestone M2):
///
/// `Queued → Pulling → Migrating? → StartingCandidate → Probing → CuttingOver →
/// Draining → Succeeded`; any failure goes through `RollingBack → Failed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DeploymentStatus {
    /// Waiting for the service's deploy lock.
    Queued,
    /// Pulling the release image.
    Pulling,
    /// Running the optional migration container.
    Migrating,
    /// Starting the candidate container.
    StartingCandidate,
    /// Waiting for the candidate to pass its readiness probe.
    Probing,
    /// Switching proxy upstreams to the candidate.
    CuttingOver,
    /// Gracefully stopping the previous container.
    Draining,
    /// Finished successfully.
    Succeeded,
    /// Undoing a failed deployment.
    RollingBack,
    /// Finished unsuccessfully; the previous release keeps serving.
    Failed,
}

impl DeploymentStatus {
    /// Every status, in lifecycle order.
    pub const ALL: [Self; 10] = [
        Self::Queued,
        Self::Pulling,
        Self::Migrating,
        Self::StartingCandidate,
        Self::Probing,
        Self::CuttingOver,
        Self::Draining,
        Self::Succeeded,
        Self::RollingBack,
        Self::Failed,
    ];

    /// Stable string form, used for persistence.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Pulling => "pulling",
            Self::Migrating => "migrating",
            Self::StartingCandidate => "starting_candidate",
            Self::Probing => "probing",
            Self::CuttingOver => "cutting_over",
            Self::Draining => "draining",
            Self::Succeeded => "succeeded",
            Self::RollingBack => "rolling_back",
            Self::Failed => "failed",
        }
    }

    /// Returns `true` once the deployment can no longer change.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed)
    }
}

impl fmt::Display for DeploymentStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DeploymentStatus {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == s)
            .ok_or_else(|| ValidationError::new("deployment status", s, "unknown status"))
    }
}

/// What started a deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum DeployTrigger {
    /// An operator, through the API, CLI or dashboard.
    #[default]
    Manual,
    /// A signed CI webhook.
    Webhook,
    /// A manual rollback to a previous release.
    Rollback,
}

impl DeployTrigger {
    /// Every trigger.
    pub const ALL: [Self; 3] = [Self::Manual, Self::Webhook, Self::Rollback];

    /// Stable string form, used for persistence.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Webhook => "webhook",
            Self::Rollback => "rollback",
        }
    }
}

impl fmt::Display for DeployTrigger {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DeployTrigger {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|t| t.as_str() == s)
            .ok_or_else(|| {
                ValidationError::new("deploy trigger", s, "expected manual, webhook or rollback")
            })
    }
}

/// One attempt to roll a [`Release`] out to a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deployment {
    /// Identifier.
    pub id: DeploymentId,
    /// Target service.
    pub service_id: ServiceId,
    /// Release being deployed.
    pub release_id: ReleaseId,
    /// The node the deployment runs on, as the Control Plane records it.
    ///
    /// `None` on a node's own copy (the protocol does not carry it: a node is
    /// identified by its session, never by what it sends) and, in `cp.db`, for
    /// deployments recorded before the fleet existed until the local node adopts
    /// them at startup.
    pub node_id: Option<NodeId>,
    /// The rollout this deployment belongs to, as the Control Plane records it.
    ///
    /// `None` on a node's own copy (the protocol does not carry it). In
    /// `cp.db` every deployment has one: deployments recorded before rollouts
    /// existed, and those a node reported without the Control Plane queueing
    /// them, form a rollout of their own.
    pub rollout_id: Option<RolloutId>,
    /// Current state.
    pub status: DeploymentStatus,
    /// What started the deployment.
    pub trigger: DeployTrigger,
    /// When the deployment was queued.
    pub started_at: Timestamp,
    /// When the deployment reached a terminal state.
    pub finished_at: Option<Timestamp>,
    /// Failure reason, when `status` is [`DeploymentStatus::Failed`].
    pub error: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_round_trips_through_strings() {
        for status in DeploymentStatus::ALL {
            assert_eq!(status.as_str().parse::<DeploymentStatus>().unwrap(), status);
        }
        assert!("nope".parse::<DeploymentStatus>().is_err());
    }

    #[test]
    fn pinned_image_prefers_the_digest() {
        let mut release = Release::new(
            ReleaseId::generate(),
            ServiceId::generate(),
            ImageRef::new("ghcr.io/acme/api:1").unwrap(),
            Timestamp::EPOCH,
        );
        assert_eq!(release.pinned_image().as_str(), "ghcr.io/acme/api:1");
        release.digest = Some(ImageRef::new("ghcr.io/acme/api@sha256:ab").unwrap());
        assert_eq!(
            release.pinned_image().as_str(),
            "ghcr.io/acme/api@sha256:ab"
        );
    }

    #[test]
    fn trigger_round_trips_through_strings() {
        for trigger in DeployTrigger::ALL {
            assert_eq!(trigger.as_str().parse::<DeployTrigger>().unwrap(), trigger);
        }
        assert!("cron".parse::<DeployTrigger>().is_err());
    }

    #[test]
    fn only_succeeded_and_failed_are_terminal() {
        let terminal: Vec<_> = DeploymentStatus::ALL
            .into_iter()
            .filter(|s| s.is_terminal())
            .collect();
        assert_eq!(
            terminal,
            [DeploymentStatus::Succeeded, DeploymentStatus::Failed]
        );
    }
}
