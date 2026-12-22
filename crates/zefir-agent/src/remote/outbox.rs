//! Deployment snapshots into the outbox.

use std::sync::Arc;

use async_trait::async_trait;
use zefir_domain::ports::{
    Clock, DeploymentRepository, OutboxRepository, ReleaseRepository, RepositoryError,
};
use zefir_domain::{
    Deployment, DeploymentEvent, DeploymentId, DeploymentSnapshot, OutboxPayload, RolloutId,
    ServiceId,
};

/// A [`DeploymentRepository`] that also appends a full [`DeploymentSnapshot`]
/// (deployment, every event so far and its release) to the outbox after every
/// insert, update and event.
///
/// The Control Plane upserts snapshots, so duplicates and reordering are
/// harmless, and the last snapshot it receives always carries the final state.
/// A failure to write the snapshot is returned like any other persistence
/// failure: the outbox lives in the same database as the deployment.
#[derive(Clone)]
pub struct OutboxDeploymentRepository {
    inner: Arc<dyn DeploymentRepository>,
    releases: Arc<dyn ReleaseRepository>,
    outbox: Arc<dyn OutboxRepository>,
    clock: Arc<dyn Clock>,
}

impl std::fmt::Debug for OutboxDeploymentRepository {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutboxDeploymentRepository")
            .finish_non_exhaustive()
    }
}

impl OutboxDeploymentRepository {
    /// Decorates `inner`; snapshots read releases from `releases` and are
    /// stamped with `clock`.
    #[must_use]
    pub fn new(
        inner: Arc<dyn DeploymentRepository>,
        releases: Arc<dyn ReleaseRepository>,
        outbox: Arc<dyn OutboxRepository>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            inner,
            releases,
            outbox,
            clock,
        }
    }

    /// Appends the current snapshot of a deployment to the outbox.
    async fn snapshot(&self, id: DeploymentId) -> Result<(), RepositoryError> {
        let deployment = self
            .inner
            .get(id)
            .await?
            .ok_or_else(|| RepositoryError::NotFound {
                entity: "deployment",
                id: id.to_string(),
            })?;
        let release = self
            .releases
            .get(deployment.release_id)
            .await?
            .ok_or_else(|| RepositoryError::NotFound {
                entity: "release",
                id: deployment.release_id.to_string(),
            })?;
        let events = self.inner.events(id).await?;
        let snapshot = DeploymentSnapshot {
            deployment,
            events,
            release,
        };
        self.outbox
            .append(&OutboxPayload::Deployment(snapshot), self.clock.now())
            .await?;
        Ok(())
    }
}

#[async_trait]
impl DeploymentRepository for OutboxDeploymentRepository {
    async fn insert(&self, deployment: &Deployment) -> Result<(), RepositoryError> {
        self.inner.insert(deployment).await?;
        self.snapshot(deployment.id).await
    }

    async fn insert_all(&self, deployments: &[Deployment]) -> Result<(), RepositoryError> {
        self.inner.insert_all(deployments).await?;
        for deployment in deployments {
            self.snapshot(deployment.id).await?;
        }
        Ok(())
    }

    async fn update(&self, deployment: &Deployment) -> Result<(), RepositoryError> {
        self.inner.update(deployment).await?;
        self.snapshot(deployment.id).await
    }

    async fn get(&self, id: DeploymentId) -> Result<Option<Deployment>, RepositoryError> {
        self.inner.get(id).await
    }

    async fn list_by_service(
        &self,
        service: ServiceId,
        limit: usize,
    ) -> Result<Vec<Deployment>, RepositoryError> {
        self.inner.list_by_service(service, limit).await
    }

    async fn list_recent(&self, limit: usize) -> Result<Vec<Deployment>, RepositoryError> {
        self.inner.list_recent(limit).await
    }

    async fn list_by_rollout(
        &self,
        rollout: RolloutId,
    ) -> Result<Vec<Deployment>, RepositoryError> {
        self.inner.list_by_rollout(rollout).await
    }

    async fn list_active(&self) -> Result<Vec<Deployment>, RepositoryError> {
        self.inner.list_active().await
    }

    async fn append_event(&self, event: &DeploymentEvent) -> Result<bool, RepositoryError> {
        let recorded = self.inner.append_event(event).await?;
        self.snapshot(event.deployment_id).await?;
        Ok(recorded)
    }

    async fn events(&self, id: DeploymentId) -> Result<Vec<DeploymentEvent>, RepositoryError> {
        self.inner.events(id).await
    }
}
