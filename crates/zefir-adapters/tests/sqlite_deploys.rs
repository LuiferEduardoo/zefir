//! Tests for the release, deployment and live-instance repositories.
#![cfg(feature = "sqlite")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::str::FromStr;

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use zefir_adapters::sqlite::{
    self, Schema, SqliteDeploymentRepository, SqliteInstanceRepository, SqliteProjectRepository,
    SqliteReleaseRepository, SqliteServiceRepository,
};
use zefir_domain::ports::{
    DeploymentRepository, InstanceRepository, ProjectRepository, ReleaseRepository,
    RepositoryError, ServiceRepository,
};
use zefir_domain::{
    DeployTrigger, Deployment, DeploymentEvent, DeploymentId, DeploymentStatus, ImageRef, NodeId,
    Project, ProjectId, ProjectName, Release, ReleaseId, RolloutId, Service, ServiceId,
    ServiceInstance, ServiceName, Timestamp,
};

struct Fixture {
    pool: sqlx::SqlitePool,
    releases: SqliteReleaseRepository,
    deployments: SqliteDeploymentRepository,
    services: Vec<ServiceId>,
}

async fn fixture() -> Fixture {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let project = Project::new(
        ProjectId::generate(),
        ProjectName::new("shop").unwrap(),
        Timestamp::EPOCH,
    );
    SqliteProjectRepository::new(pool.clone())
        .insert(&project)
        .await
        .unwrap();
    let repo = SqliteServiceRepository::new(pool.clone());
    let mut services = Vec::new();
    for name in ["api", "web"] {
        let service = Service::new(
            ServiceId::generate(),
            project.id,
            ServiceName::new(name).unwrap(),
            ImageRef::new("traefik/whoami").unwrap(),
            Timestamp::EPOCH,
        );
        repo.insert(&service).await.unwrap();
        services.push(service.id);
    }
    Fixture {
        pool: pool.clone(),
        releases: SqliteReleaseRepository::new(pool.clone()),
        deployments: SqliteDeploymentRepository::new(pool),
        services,
    }
}

fn release(service: ServiceId, image: &str, at: i64) -> Release {
    Release::new(
        ReleaseId::generate(),
        service,
        ImageRef::new(image).unwrap(),
        Timestamp::from_millis(at),
    )
}

fn deployment(release: &Release, at: i64) -> Deployment {
    Deployment {
        id: DeploymentId::generate(),
        service_id: release.service_id,
        release_id: release.id,
        node_id: None,
        rollout_id: None,
        status: DeploymentStatus::Queued,
        trigger: DeployTrigger::Webhook,
        started_at: Timestamp::from_millis(at),
        finished_at: None,
        error: None,
    }
}

fn names(images: &[ImageRef]) -> Vec<&str> {
    images.iter().map(ImageRef::as_str).collect()
}

#[tokio::test]
async fn releases_round_trip_and_track_deployment() {
    let f = fixture().await;
    let api = f.services[0];
    let rel = release(api, "ghcr.io/acme/api:1", 1);
    f.releases.insert(&rel).await.unwrap();
    assert_eq!(f.releases.get(rel.id).await.unwrap().unwrap(), rel);
    assert_eq!(f.releases.list_deployed(api, 5).await.unwrap(), []);

    let digest = ImageRef::new("ghcr.io/acme/api@sha256:aa").unwrap();
    f.releases
        .mark_deployed(rel.id, Some(digest.clone()), Timestamp::from_millis(2))
        .await
        .unwrap();
    let stored = f.releases.get(rel.id).await.unwrap().unwrap();
    assert_eq!(stored.digest, Some(digest));
    assert_eq!(stored.deployed_at, Some(Timestamp::from_millis(2)));
    assert_eq!(f.releases.list_deployed(api, 5).await.unwrap(), [stored]);

    let err = f
        .releases
        .mark_deployed(ReleaseId::generate(), None, Timestamp::EPOCH)
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::NotFound { .. }), "{err:?}");
}

#[tokio::test]
async fn retention_keeps_the_last_deployed_releases_of_every_service() {
    let f = fixture().await;
    let (api, web) = (f.services[0], f.services[1]);
    for version in 1..=4 {
        let rel = release(api, &format!("acme/api:{version}"), version);
        f.releases.insert(&rel).await.unwrap();
        f.releases
            .mark_deployed(rel.id, None, Timestamp::from_millis(version * 10))
            .await
            .unwrap();
    }
    // Queued but never deployed: not a rollback target, not retained.
    f.releases
        .insert(&release(api, "acme/api:5", 50))
        .await
        .unwrap();
    let web_release = release(web, "acme/web:1", 1);
    f.releases.insert(&web_release).await.unwrap();
    f.releases
        .mark_deployed(
            web_release.id,
            Some(ImageRef::new("acme/web@sha256:bb").unwrap()),
            Timestamp::from_millis(5),
        )
        .await
        .unwrap();

    let deployed = f.releases.list_deployed(api, 2).await.unwrap();
    assert_eq!(
        deployed
            .iter()
            .map(|r| r.image.as_str())
            .collect::<Vec<_>>(),
        ["acme/api:4", "acme/api:3"]
    );
    assert_eq!(
        names(&f.releases.retained_images(2).await.unwrap()),
        [
            "acme/api:3",
            "acme/api:4",
            "acme/web:1",
            "acme/web@sha256:bb"
        ]
    );
    assert_eq!(
        names(&f.releases.images_of_service(api).await.unwrap()),
        [
            "acme/api:1",
            "acme/api:2",
            "acme/api:3",
            "acme/api:4",
            "acme/api:5"
        ]
    );
}

#[tokio::test]
async fn one_active_deployment_per_service() {
    let f = fixture().await;
    let (api, web) = (f.services[0], f.services[1]);
    let rel = release(api, "acme/api:1", 1);
    f.releases.insert(&rel).await.unwrap();
    let mut first = deployment(&rel, 1);
    f.deployments.insert(&first).await.unwrap();

    let err = f
        .deployments
        .insert(&deployment(&rel, 2))
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err:?}");

    // Other services are not locked.
    let web_rel = release(web, "acme/web:1", 1);
    f.releases.insert(&web_rel).await.unwrap();
    f.deployments
        .insert(&deployment(&web_rel, 3))
        .await
        .unwrap();
    assert_eq!(f.deployments.list_active().await.unwrap().len(), 2);

    // Finishing releases the lock.
    for status in [DeploymentStatus::RollingBack, DeploymentStatus::Failed] {
        first
            .transition(status, Timestamp::from_millis(4), Some("boom".into()))
            .unwrap();
    }
    f.deployments.update(&first).await.unwrap();
    assert_eq!(f.deployments.get(first.id).await.unwrap().unwrap(), first);
    f.deployments.insert(&deployment(&rel, 5)).await.unwrap();

    let history = f.deployments.list_by_service(api, 10).await.unwrap();
    assert_eq!(history.len(), 2);
    assert_eq!(history[1], first, "most recent first");
}

#[tokio::test]
async fn events_are_kept_in_order() {
    let f = fixture().await;
    let rel = release(f.services[0], "acme/api:1", 1);
    f.releases.insert(&rel).await.unwrap();
    let deploy = deployment(&rel, 1);
    f.deployments.insert(&deploy).await.unwrap();
    let statuses = [
        DeploymentStatus::Queued,
        DeploymentStatus::Pulling,
        DeploymentStatus::StartingCandidate,
    ];
    for (i, status) in statuses.into_iter().enumerate() {
        f.deployments
            .append_event(&DeploymentEvent {
                deployment_id: deploy.id,
                status,
                message: format!("step {i}"),
                output: (i == 2).then(|| "Error: boom\nexit 1".to_owned()),
                at: Timestamp::from_millis(10),
            })
            .await
            .unwrap();
    }
    let events = f.deployments.events(deploy.id).await.unwrap();
    assert_eq!(
        events.iter().map(|e| e.status).collect::<Vec<_>>(),
        statuses
    );
    assert_eq!(events[2].message, "step 2");
    assert_eq!(events[2].output.as_deref(), Some("Error: boom\nexit 1"));
    assert_eq!(events[0].output, None);
}

#[tokio::test]
async fn an_event_is_recorded_once_in_the_control_plane() {
    let f = fixture().await;
    let rel = release(f.services[0], "acme/api:1", 1);
    f.releases.insert(&rel).await.unwrap();
    let deploy = deployment(&rel, 1);
    f.deployments.insert(&deploy).await.unwrap();
    let event = DeploymentEvent {
        deployment_id: deploy.id,
        status: DeploymentStatus::Probing,
        message: "probing".into(),
        output: None,
        at: Timestamp::from_millis(10),
    };

    assert!(f.deployments.append_event(&event).await.unwrap());
    assert!(!f.deployments.append_event(&event).await.unwrap());
    // Concurrent writers of the same event record it once.
    let (a, b) = tokio::join!(
        f.deployments.append_event(&event),
        f.deployments.append_event(&event)
    );
    assert!(!a.unwrap() && !b.unwrap());
    // Any difference makes another event.
    let later = DeploymentEvent {
        at: Timestamp::from_millis(11),
        ..event.clone()
    };
    assert!(f.deployments.append_event(&later).await.unwrap());
    assert_eq!(
        f.deployments.events(deploy.id).await.unwrap(),
        [event, later]
    );
}

#[tokio::test]
async fn the_migration_drops_duplicate_events() {
    let pool = control_at(8).await;
    sqlx::query(
        "INSERT INTO projects (id, name, created_at) VALUES ('p', 'shop', 0); \
         INSERT INTO services (id, project_id, name, image, tier, stop_grace_ms, \
         desired_state, created_at, updated_at) \
         VALUES ('s', 'p', 'api', 'acme/api:1', 'normal', 0, 'running', 0, 0); \
         INSERT INTO releases (id, service_id, image, created_at) VALUES ('r', 's', 'acme/api:1', 0); \
         INSERT INTO deployments (id, service_id, release_id, status, started_at) \
         VALUES ('d', 's', 'r', 'probing', 0); \
         INSERT INTO deployment_events (deployment_id, status, message, at) VALUES \
         ('d', 'queued', 'queued', 1), ('d', 'probing', 'probing', 2), \
         ('d', 'probing', 'probing', 2), ('d', 'probing', 'again', 2);",
    )
    .execute(&pool)
    .await
    .unwrap();

    sqlx::migrate!("./migrations/control")
        .run(&pool)
        .await
        .unwrap();

    let rows: Vec<(i64, String)> =
        sqlx::query_as("SELECT id, message FROM deployment_events ORDER BY id")
            .fetch_all(&pool)
            .await
            .unwrap();
    assert_eq!(
        rows,
        [
            (1, "queued".to_owned()),
            (2, "probing".to_owned()),
            (4, "again".to_owned())
        ]
    );
}

/// Applies the control migrations up to `version` on a fresh in-memory database.
async fn control_at(version: i64) -> sqlx::SqlitePool {
    let options = SqliteConnectOptions::from_str("sqlite::memory:")
        .unwrap()
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!("./migrations/control")
        .run_to(version, &pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
async fn rollouts_are_inserted_whole_and_listed() {
    let f = fixture().await;
    let pool = f.pool.clone();
    let nodes: Vec<NodeId> = (0..3).map(|_| NodeId::generate()).collect();
    for (i, node) in nodes.iter().enumerate() {
        sqlx::query("INSERT INTO nodes (id, name, status, created_at) VALUES (?, ?, 'online', 0)")
            .bind(node.to_string())
            .bind(format!("edge-{i}"))
            .execute(&pool)
            .await
            .unwrap();
    }
    let rel = release(f.services[0], "acme/api:1", 1);
    f.releases.insert(&rel).await.unwrap();
    let rollout = RolloutId::generate();
    let on = |node: NodeId| Deployment {
        node_id: Some(node),
        rollout_id: Some(rollout),
        ..deployment(&rel, 1)
    };
    let first = [on(nodes[0]), on(nodes[1])];
    f.deployments.insert_all(&first).await.unwrap();
    assert_eq!(
        f.deployments.list_by_rollout(rollout).await.unwrap().len(),
        2
    );
    assert_eq!(
        f.deployments.get(first[0].id).await.unwrap().unwrap(),
        first[0]
    );

    // The lock is per (service, node): one locked node refuses the whole
    // rollout, nothing of it is recorded.
    let other = RolloutId::generate();
    let second = [
        Deployment {
            rollout_id: Some(other),
            ..on(nodes[2])
        },
        Deployment {
            rollout_id: Some(other),
            ..on(nodes[1])
        },
    ];
    let err = f.deployments.insert_all(&second).await.unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err:?}");
    assert_eq!(f.deployments.list_by_rollout(other).await.unwrap(), []);
    assert!(f.deployments.get(second[0].id).await.unwrap().is_none());
}

#[tokio::test]
async fn the_migration_puts_earlier_deployments_in_rollouts_of_their_own() {
    let pool = control_at(9).await;
    sqlx::query(
        "INSERT INTO projects (id, name, created_at) VALUES ('p', 'shop', 0); \
         INSERT INTO services (id, project_id, name, image, tier, stop_grace_ms, \
         desired_state, created_at, updated_at) \
         VALUES ('s', 'p', 'api', 'acme/api:1', 'normal', 0, 'running', 0, 0); \
         INSERT INTO releases (id, service_id, image, created_at) VALUES ('r', 's', 'acme/api:1', 0); \
         INSERT INTO deployments (id, service_id, release_id, status, started_at) \
         VALUES ('01a29e1b-dd0b-7496-837a-c8296b561823', 's', 'r', 'succeeded', 0);",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::migrate!("./migrations/control")
        .run(&pool)
        .await
        .unwrap();
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as("SELECT id, rollout_id FROM deployments")
            .fetch_all(&pool)
            .await
            .unwrap();
    let id = "01a29e1b-dd0b-7496-837a-c8296b561823".to_owned();
    assert_eq!(rows, [(id.clone(), Some(id))]);
}

#[tokio::test]
async fn instances_are_replaced_per_service() {
    let pool = sqlite::open_in_memory(Schema::Agent).await.unwrap();
    let repo = SqliteInstanceRepository::new(pool);
    let service = ServiceId::generate();
    let instance = |container: &str, at| ServiceInstance {
        service_id: service,
        container: container.to_owned(),
        release_id: ReleaseId::generate(),
        image: ImageRef::new("acme/api:1").unwrap(),
        updated_at: Timestamp::from_millis(at),
    };
    assert_eq!(repo.get(service).await.unwrap(), None);
    repo.put(&instance("zefir-shop--api-aaaa", 1))
        .await
        .unwrap();
    let second = instance("zefir-shop--api-bbbb", 2);
    repo.put(&second).await.unwrap();
    assert_eq!(repo.get(service).await.unwrap(), Some(second.clone()));
    assert_eq!(repo.list().await.unwrap(), [second]);
    repo.delete(service).await.unwrap();
    assert_eq!(repo.list().await.unwrap(), []);
}
