//! The progress sink on its own: snapshot upserts into `cp.db`, in any order
//! and any number of times.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Barrier;
use zefir_adapters::sqlite::{SqliteProjectRepository, SqliteServiceRepository};
use zefir_control::fleet::{ProgressPorts, ProgressSink, SnapshotOutcome};
use zefir_domain::ports::{DeploymentRepository, ReleaseRepository as _, RepositoryError};
use zefir_domain::{
    DeployTrigger, Deployment, DeploymentEvent, DeploymentId, DeploymentSnapshot, DeploymentStatus,
    ImageRef, NodeId, NodeName, Release, ReleaseId, RolloutId, ServiceId, Timestamp,
};

use support::CpDb;

fn sink(db: &CpDb) -> ProgressSink {
    sink_over(db, db.deployments.clone())
}

fn sink_over(db: &CpDb, deployments: Arc<dyn DeploymentRepository>) -> ProgressSink {
    ProgressSink::new(
        ProgressPorts {
            deployments,
            releases: db.releases.clone(),
            services: Arc::new(SqliteServiceRepository::new(db.pool.clone())),
            projects: Arc::new(SqliteProjectRepository::new(db.pool.clone())),
        },
        None,
    )
}

/// A node the snapshots come from.
async fn node(db: &CpDb, name: &str) -> (NodeId, NodeName) {
    let node = db.node(name).await;
    (node.id, node.name)
}

fn event(deployment: &Deployment, status: DeploymentStatus, at: i64) -> DeploymentEvent {
    DeploymentEvent {
        deployment_id: deployment.id,
        status,
        message: format!("{status}"),
        output: None,
        at: Timestamp::from_millis(at),
    }
}

/// The snapshots a node sends while running `deployment` to success.
fn history(deployment: &Deployment, release: &Release) -> Vec<DeploymentSnapshot> {
    let mut snapshots = Vec::new();
    let mut current = deployment.clone();
    let mut events = Vec::new();
    for (i, status) in [
        DeploymentStatus::Queued,
        DeploymentStatus::Pulling,
        DeploymentStatus::Probing,
        DeploymentStatus::Succeeded,
    ]
    .into_iter()
    .enumerate()
    {
        let at = 1_000 + i64::try_from(i).unwrap();
        current.status = status;
        events.push(event(&current, status, at));
        let mut release = release.clone();
        if status == DeploymentStatus::Succeeded {
            current.finished_at = Some(Timestamp::from_millis(at));
            release.deployed_at = Some(Timestamp::from_millis(at));
        }
        snapshots.push(DeploymentSnapshot {
            deployment: current.clone(),
            events: events.clone(),
            release,
        });
    }
    snapshots
}

fn queued(service: ServiceId) -> (Deployment, Release) {
    let release = Release::new(
        ReleaseId::generate(),
        service,
        ImageRef::new("acme/api:1").unwrap(),
        Timestamp::from_millis(900),
    );
    let deployment = Deployment {
        id: DeploymentId::generate(),
        service_id: service,
        release_id: release.id,
        node_id: None,
        rollout_id: None,
        status: DeploymentStatus::Queued,
        trigger: DeployTrigger::Webhook,
        started_at: Timestamp::from_millis(1_000),
        finished_at: None,
        error: None,
    };
    (deployment, release)
}

#[tokio::test]
async fn unknown_deployments_are_inserted_and_followed_to_the_end() {
    let dir = tempfile::TempDir::new().unwrap();
    let db = CpDb::open(&dir).await;
    let definition = db.service("api").await;
    let (deployment, release) = queued(definition.service.id);
    let sink = sink(&db);
    let snapshots = history(&deployment, &release);
    let (node, name) = node(&db, "edge-1").await;

    let outcomes = {
        let mut outcomes = Vec::new();
        for snapshot in snapshots.clone() {
            outcomes.push(sink.apply(node, &name, snapshot).await.unwrap());
        }
        outcomes
    };
    assert_eq!(
        outcomes,
        [
            SnapshotOutcome::Recorded,
            SnapshotOutcome::Recorded,
            SnapshotOutcome::Recorded,
            SnapshotOutcome::Finished(DeploymentStatus::Succeeded),
        ]
    );
    let stored = db.deployments.get(deployment.id).await.unwrap().unwrap();
    // Recorded on the node that sent it (the wire carries no node).
    assert_eq!(stored.node_id, Some(node));
    assert_eq!(
        stored,
        Deployment {
            node_id: Some(node),
            // A deployment the Control Plane did not queue forms its own rollout.
            rollout_id: Some(RolloutId::from_uuid(deployment.id.as_uuid())),
            ..snapshots[3].deployment.clone()
        }
    );
    assert_eq!(db.deployments.events(deployment.id).await.unwrap().len(), 4);
    let live = db.releases.get(release.id).await.unwrap().unwrap();
    assert_eq!(live.deployed_at, Some(Timestamp::from_millis(1_003)));

    // Replays, in any order, change nothing.
    for snapshot in snapshots.into_iter().rev() {
        assert_eq!(
            sink.apply(node, &name, snapshot).await.unwrap(),
            SnapshotOutcome::Unchanged
        );
    }
    assert_eq!(
        db.deployments.get(deployment.id).await.unwrap().unwrap(),
        stored
    );
    assert_eq!(db.deployments.events(deployment.id).await.unwrap().len(), 4);
}

#[tokio::test]
async fn snapshots_of_unknown_services_are_rejected() {
    let dir = tempfile::TempDir::new().unwrap();
    let db = CpDb::open(&dir).await;
    let (deployment, release) = queued(ServiceId::generate());
    let snapshot = history(&deployment, &release).remove(0);
    let (node, name) = node(&db, "edge-1").await;
    assert_eq!(
        sink(&db).apply(node, &name, snapshot).await.unwrap(),
        SnapshotOutcome::Rejected
    );
    assert!(db.deployments.get(deployment.id).await.unwrap().is_none());
}

#[tokio::test]
async fn a_node_cannot_report_the_deployments_of_another() {
    let dir = tempfile::TempDir::new().unwrap();
    let db = CpDb::open(&dir).await;
    let definition = db.service("api").await;
    let (deployment, release) = queued(definition.service.id);
    let snapshots = history(&deployment, &release);
    let sink = sink(&db);
    let (owner, owner_name) = node(&db, "edge-1").await;
    let (other, other_name) = node(&db, "edge-2").await;

    assert_eq!(
        sink.apply(owner, &owner_name, snapshots[1].clone())
            .await
            .unwrap(),
        SnapshotOutcome::Recorded
    );
    let before = db.deployments.get(deployment.id).await.unwrap().unwrap();
    // Even a snapshot that would finish the deployment changes nothing.
    assert_eq!(
        sink.apply(other, &other_name, snapshots[3].clone())
            .await
            .unwrap(),
        SnapshotOutcome::Rejected
    );
    assert_eq!(
        db.deployments.get(deployment.id).await.unwrap().unwrap(),
        before
    );
    assert_eq!(before.node_id, Some(owner));
    assert_eq!(db.deployments.events(deployment.id).await.unwrap().len(), 2);
}

/// A deployment repository whose `events` waits until every concurrent reader
/// has read: each one then sees the events recorded before any of them wrote.
struct ReadersMeet {
    inner: Arc<dyn DeploymentRepository>,
    barrier: Barrier,
}

#[async_trait]
impl DeploymentRepository for ReadersMeet {
    async fn insert(&self, deployment: &Deployment) -> Result<(), RepositoryError> {
        self.inner.insert(deployment).await
    }
    async fn insert_all(&self, deployments: &[Deployment]) -> Result<(), RepositoryError> {
        self.inner.insert_all(deployments).await
    }
    async fn update(&self, deployment: &Deployment) -> Result<(), RepositoryError> {
        self.inner.update(deployment).await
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
        self.inner.append_event(event).await
    }
    async fn events(&self, id: DeploymentId) -> Result<Vec<DeploymentEvent>, RepositoryError> {
        let events = self.inner.events(id).await?;
        self.barrier.wait().await;
        Ok(events)
    }
}

/// Two sessions of one node (the old one still closing after a Control Plane
/// restart, and the new one) upsert the same snapshot at once: both read the
/// stored events before either appends, and each event is still recorded once.
#[tokio::test]
async fn concurrent_upserts_of_one_snapshot_record_each_event_once() {
    let dir = tempfile::TempDir::new().unwrap();
    let db = CpDb::open(&dir).await;
    let definition = db.service("api").await;
    let (deployment, release) = queued(definition.service.id);
    let snapshots = history(&deployment, &release);
    let (node, name) = node(&db, "edge-1").await;
    sink(&db)
        .apply(node, &name, snapshots[0].clone())
        .await
        .unwrap();

    let meeting: Arc<dyn DeploymentRepository> = Arc::new(ReadersMeet {
        inner: db.deployments.clone(),
        barrier: Barrier::new(2),
    });
    let (old, new) = (sink_over(&db, meeting.clone()), sink_over(&db, meeting));
    let (a, b) = tokio::join!(
        old.apply(node, &name, snapshots[2].clone()),
        new.apply(node, &name, snapshots[2].clone())
    );
    // Whether the second one also updated the status depends on timing; the
    // events never do.
    let outcomes = [a.unwrap(), b.unwrap()];
    assert!(
        outcomes.contains(&SnapshotOutcome::Recorded),
        "{outcomes:?}"
    );
    let events = db.deployments.events(deployment.id).await.unwrap();
    assert_eq!(events, snapshots[2].events);
}
