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
    ImageRef, NodeName, Release, ReleaseId, ServiceId, Timestamp,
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

fn node() -> NodeName {
    NodeName::new("edge-1").unwrap()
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

    let outcomes = {
        let mut outcomes = Vec::new();
        for snapshot in snapshots.clone() {
            outcomes.push(sink.apply(&node(), snapshot).await.unwrap());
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
    assert_eq!(stored, snapshots[3].deployment);
    assert_eq!(db.deployments.events(deployment.id).await.unwrap().len(), 4);
    let live = db.releases.get(release.id).await.unwrap().unwrap();
    assert_eq!(live.deployed_at, Some(Timestamp::from_millis(1_003)));

    // Replays, in any order, change nothing.
    for snapshot in snapshots.into_iter().rev() {
        assert_eq!(
            sink.apply(&node(), snapshot).await.unwrap(),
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
    assert_eq!(
        sink(&db).apply(&node(), snapshot).await.unwrap(),
        SnapshotOutcome::Rejected
    );
    assert!(db.deployments.get(deployment.id).await.unwrap().is_none());
}
