//! The progress sink on its own: snapshot upserts into `cp.db`, in any order
//! and any number of times.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::sync::Arc;

use zefir_adapters::sqlite::{SqliteProjectRepository, SqliteServiceRepository};
use zefir_control::fleet::{ProgressPorts, ProgressSink, SnapshotOutcome};
use zefir_domain::ports::{DeploymentRepository as _, ReleaseRepository as _};
use zefir_domain::{
    DeployTrigger, Deployment, DeploymentEvent, DeploymentId, DeploymentSnapshot, DeploymentStatus,
    ImageRef, NodeId, NodeName, Release, ReleaseId, ServiceId, Timestamp,
};

use support::CpDb;

fn sink(db: &CpDb) -> ProgressSink {
    ProgressSink::new(
        ProgressPorts {
            deployments: db.deployments.clone(),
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
