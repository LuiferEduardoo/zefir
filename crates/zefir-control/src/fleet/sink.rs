//! [`ProgressSink`]: the deployment snapshots of remote nodes, upserted into
//! `cp.db`.

use std::collections::HashSet;
use std::sync::Arc;

use tracing::{info, warn};
use zefir_domain::monitor::ServiceRef;
use zefir_domain::ports::{
    DeploymentRepository, ProjectRepository, ReleaseRepository, RepositoryError, ServiceRepository,
};
use zefir_domain::{
    Deployment, DeploymentEvent, DeploymentSnapshot, DeploymentStatus, NodeId, NodeName, Release,
    RolloutId,
};

use crate::monitoring::MonitoringHub;

/// The `cp.db` repositories a [`ProgressSink`] writes and reads.
#[derive(Clone)]
pub struct ProgressPorts {
    /// Deployments and their events.
    pub deployments: Arc<dyn DeploymentRepository>,
    /// Releases (`deployed_at` and the digest).
    pub releases: Arc<dyn ReleaseRepository>,
    /// Names the service in alerts.
    pub services: Arc<dyn ServiceRepository>,
    /// Names the project in alerts.
    pub projects: Arc<dyn ProjectRepository>,
}

/// What [`ProgressSink::apply`] did with a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SnapshotOutcome {
    /// The snapshot was recorded (new state, events or release changes).
    Recorded,
    /// The snapshot finished the deployment (it was active before).
    Finished(DeploymentStatus),
    /// Nothing new: a duplicate, or an older snapshot of a deployment that
    /// already finished.
    Unchanged,
    /// The snapshot cannot be recorded (for example its service was deleted);
    /// it is logged and acknowledged so the node stops sending it.
    Rejected,
}

/// Upserts the [`DeploymentSnapshot`]s remote nodes send through their outbox,
/// so `cp.db` follows deployments that run on other servers, even those that
/// finished while the Control Plane was down.
///
/// A snapshot holds the full state of one deployment, so duplicates and
/// reordering are harmless:
///
/// - every deployment is recorded on the node that sent it (the wire does not
///   carry a node, [`Deployment::node_id`]); a snapshot of a deployment that
///   `cp.db` records on another node is rejected;
/// - a deployment keeps the rollout the Control Plane queued it in (the wire
///   does not carry it either, [`Deployment::rollout_id`]); one `cp.db` does
///   not know forms a rollout of its own;
/// - an unknown release or deployment is inserted (the node's copy wins);
/// - a known deployment takes the snapshot's status, finish time and error,
///   unless it already finished (a finished deployment never changes);
/// - events the Control Plane does not have yet are appended (an event is
///   identified by its status, message and time; the store keeps them unique,
///   so concurrent upserts of one snapshot record each event once);
/// - a release that went live gets its `deployed_at` and digest.
///
/// When a snapshot finishes a deployment as failed, the sink raises its deploy
/// alert, naming the node (exactly once: later duplicates find it finished).
#[derive(Clone)]
pub struct ProgressSink {
    ports: ProgressPorts,
    hub: Option<Arc<MonitoringHub>>,
}

impl std::fmt::Debug for ProgressSink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProgressSink")
            .field("alerts", &self.hub.is_some())
            .finish_non_exhaustive()
    }
}

impl ProgressSink {
    /// Records snapshots through `ports`; failures raise alerts through `hub`.
    #[must_use]
    pub fn new(ports: ProgressPorts, hub: Option<Arc<MonitoringHub>>) -> Self {
        Self { ports, hub }
    }

    /// Upserts a snapshot sent by the node `node` (named `name`).
    ///
    /// # Errors
    ///
    /// Only storage failures ([`RepositoryError::Backend`]): the snapshot may
    /// be recorded later, so the caller must not acknowledge it. Every other
    /// failure is logged and reported as [`SnapshotOutcome::Rejected`].
    pub async fn apply(
        &self,
        node: NodeId,
        name: &NodeName,
        snapshot: DeploymentSnapshot,
    ) -> Result<SnapshotOutcome, RepositoryError> {
        let id = snapshot.deployment.id;
        match self.upsert(node, name, snapshot).await {
            Ok(outcome) => Ok(outcome),
            Err(err @ RepositoryError::Backend(_)) => Err(err),
            Err(err) => {
                warn!(node = %name, deployment = %id, error = %err, "rejected a deployment snapshot");
                Ok(SnapshotOutcome::Rejected)
            }
        }
    }

    async fn upsert(
        &self,
        node: NodeId,
        name: &NodeName,
        snapshot: DeploymentSnapshot,
    ) -> Result<SnapshotOutcome, RepositoryError> {
        let DeploymentSnapshot {
            mut deployment,
            events,
            release,
        } = snapshot;
        deployment.node_id = Some(node);
        let stored = self.ports.deployments.get(deployment.id).await?;
        if let Some(stored) = &stored
            && stored.node_id != deployment.node_id
        {
            return Err(RepositoryError::Conflict(format!(
                "deployment {} is recorded on another node",
                deployment.id
            )));
        }
        // The wire carries no rollout either: a known deployment keeps its
        // own, an unknown one forms a rollout of its own (like the
        // deployments migration 0010 found).
        deployment.rollout_id = match &stored {
            Some(stored) => stored.rollout_id,
            None => Some(RolloutId::from_uuid(deployment.id.as_uuid())),
        };
        let mut changed = self.upsert_release(&release).await?;

        let was_active = match &stored {
            None => {
                self.ports.deployments.insert(&deployment).await?;
                changed = true;
                true
            }
            Some(stored) if stored.status.is_terminal() => false,
            Some(stored) => {
                if *stored != deployment {
                    self.ports.deployments.update(&deployment).await?;
                    changed = true;
                }
                true
            }
        };
        changed |= self.append_new_events(&deployment, events).await?;

        if was_active && deployment.status.is_terminal() {
            info!(node = %name, deployment = %deployment.id, status = %deployment.status, "remote deployment finished");
            if deployment.status == DeploymentStatus::Failed {
                self.alert_failure(name, &deployment).await;
            }
            return Ok(SnapshotOutcome::Finished(deployment.status));
        }
        Ok(if changed {
            SnapshotOutcome::Recorded
        } else {
            SnapshotOutcome::Unchanged
        })
    }

    /// Inserts an unknown release or records that it went live; `true` when
    /// something changed.
    async fn upsert_release(&self, release: &Release) -> Result<bool, RepositoryError> {
        match self.ports.releases.get(release.id).await? {
            None => {
                self.ports.releases.insert(release).await?;
                Ok(true)
            }
            Some(stored) => match release.deployed_at {
                Some(at) if stored.deployed_at.is_none() => {
                    self.ports
                        .releases
                        .mark_deployed(release.id, release.digest.clone(), at)
                        .await?;
                    Ok(true)
                }
                _ => Ok(false),
            },
        }
    }

    /// Appends the events of `deployment` that `cp.db` does not have yet.
    async fn append_new_events(
        &self,
        deployment: &Deployment,
        events: Vec<DeploymentEvent>,
    ) -> Result<bool, RepositoryError> {
        let stored = self.ports.deployments.events(deployment.id).await?;
        let mut known: HashSet<(DeploymentStatus, String, i64)> = stored
            .into_iter()
            .map(|e| (e.status, e.message, e.at.as_millis()))
            .collect();
        let mut appended = false;
        for event in events {
            if event.deployment_id != deployment.id {
                continue;
            }
            // The read above only skips the events already known; the insert
            // itself is idempotent, so another session of the same node
            // upserting this snapshot at the same time cannot duplicate one.
            if known.insert((event.status, event.message.clone(), event.at.as_millis())) {
                appended |= self.ports.deployments.append_event(&event).await?;
            }
        }
        Ok(appended)
    }

    /// Raises the deploy alert of a failed remote deployment. Lookup failures
    /// are logged: alerting never fails the snapshot.
    async fn alert_failure(&self, node: &NodeName, deployment: &Deployment) {
        let Some(hub) = &self.hub else {
            return;
        };
        let service = match self.service_ref(deployment).await {
            Ok(service) => service,
            Err(err) => {
                warn!(deployment = %deployment.id, error = %err, "cannot name the service of a failed deployment");
                return;
            }
        };
        // A failure rolls back to the live release, if there is one.
        let rolled_back = match self
            .ports
            .releases
            .list_deployed(deployment.service_id, 1)
            .await
        {
            Ok(live) => live.iter().any(|r| r.id != deployment.release_id),
            Err(err) => {
                warn!(deployment = %deployment.id, error = %err, "cannot read the live release");
                false
            }
        };
        hub.deploy_failed_on(Some(node), &service, deployment, rolled_back)
            .await;
    }

    async fn service_ref(&self, deployment: &Deployment) -> Result<ServiceRef, RepositoryError> {
        let service = self
            .ports
            .services
            .get(deployment.service_id)
            .await?
            .ok_or_else(|| RepositoryError::NotFound {
                entity: "service",
                id: deployment.service_id.to_string(),
            })?;
        let project = self
            .ports
            .projects
            .get(service.project_id)
            .await?
            .ok_or_else(|| RepositoryError::NotFound {
                entity: "project",
                id: service.project_id.to_string(),
            })?;
        Ok(ServiceRef {
            id: service.id,
            project: project.name,
            name: service.name,
        })
    }
}
