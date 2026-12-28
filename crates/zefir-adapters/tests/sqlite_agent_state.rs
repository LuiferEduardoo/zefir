//! Tests for a remote agent's `agent.db` repositories: desired state, outbox,
//! applied commands, identity and the mirrored deployment history.
#![cfg(all(feature = "sqlite", feature = "crypto"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use sqlx::Row;
use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, AgentIdentity, Schema, SqliteAppliedCommandRepository, SqliteDeploymentRepository,
    SqliteDesiredStateRepository, SqliteIdentityStore, SqliteOutboxRepository,
    SqliteReleaseRepository,
};
use zefir_domain::backup::{BackupJob, BackupKey, JobKind, JobPhase, SafetyBackup, StoredObject};
use zefir_domain::monitor::{HealthState, HealthTransition, MonitorEvent, ServiceRef};
use zefir_domain::ports::{
    AppliedCommandRepository, DeploymentRepository, DesiredStateRepository, ManualClock,
    OutboxRepository, ReleaseRepository, RepositoryError, SecretCipher,
};
use zefir_domain::{
    AppliedCommand, BackupId, CommandId, DeployStrategy, DeployTrigger, Deployment,
    DeploymentEvent, DeploymentId, DeploymentSnapshot, DeploymentStatus, DesiredSecret,
    DesiredService, DesiredSnapshot, DesiredSpec, DomainId, EnvKey, Exposure, Hostname, ImageRef,
    NodeId, OutboxBound, OutboxKind, OutboxPayload, OutboxSeq, ProbeSpec, Project, ProjectId,
    ProjectName, Release, ReleaseId, SecretRef, SecretScope, SecretValue, Service, ServiceDomain,
    ServiceId, ServiceName, Timestamp,
};

async fn agent_db() -> sqlx::SqlitePool {
    sqlite::open_in_memory(Schema::Agent).await.unwrap()
}

// ---------------------------------------------------------------------------
// Desired state
// ---------------------------------------------------------------------------

fn cipher() -> Arc<XChaChaCipher> {
    Arc::new(XChaChaCipher::new(node_key()))
}

fn node_key() -> MasterKey {
    MasterKey::generate().unwrap()
}

fn desired_repo(
    pool: sqlx::SqlitePool,
    cipher: Arc<XChaChaCipher>,
) -> SqliteDesiredStateRepository {
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_000)));
    SqliteDesiredStateRepository::new(pool, cipher, clock)
}

fn project(name: &str) -> Project {
    Project::new(
        ProjectId::generate(),
        ProjectName::new(name).unwrap(),
        Timestamp::from_millis(5),
    )
}

/// A public service with every optional field set, and two secrets.
fn desired(project: &Project, name: &str, secret: &str) -> DesiredService {
    let mut service = Service::new(
        ServiceId::generate(),
        project.id,
        ServiceName::new(name).unwrap(),
        ImageRef::new("ghcr.io/acme/api:1").unwrap(),
        Timestamp::from_millis(7),
    );
    service.exposure = Exposure::Public {
        port: NonZeroU16::new(8080).unwrap(),
    };
    service.env.insert(EnvKey::new("MODE").unwrap(), "prod");
    service.secrets.push(SecretRef {
        key: EnvKey::new("TOKEN").unwrap(),
    });
    service.probe = Some(ProbeSpec::http("/healthz").unwrap());
    service.migrate_cmd = Some(vec!["migrate".into(), "up".into()]);
    service.command = Some(vec!["serve".into()]);
    service.volumes = vec![
        zefir_domain::Volume {
            source: "pgdata".parse().unwrap(),
            target: "/var/lib/data".parse().unwrap(),
            read_only: false,
        },
        zefir_domain::Volume {
            source: "/srv/acme/uploads".parse().unwrap(),
            target: "/app/uploads".parse().unwrap(),
            read_only: true,
        },
    ];
    service.stop_grace = Duration::from_secs(30);
    service.updated_at = Timestamp::from_millis(42);
    let domains = vec![ServiceDomain {
        id: DomainId::generate(),
        service_id: service.id,
        hostname: Hostname::new(format!("{name}.example.com")).unwrap(),
        path: None,
        created_at: Timestamp::from_millis(9),
    }];
    let secrets = vec![
        DesiredSecret {
            scope: SecretScope::Project(project.id),
            key: EnvKey::new("TOKEN").unwrap(),
            value: SecretValue::new(format!("{secret}-project")),
        },
        DesiredSecret {
            scope: SecretScope::Service(service.id),
            key: EnvKey::new("TOKEN").unwrap(),
            value: SecretValue::new(secret),
        },
    ];
    DesiredService {
        spec: DesiredSpec {
            project: project.clone(),
            service,
            domains,
            revision: 42,
        },
        secrets,
    }
}

fn snapshot(services: Vec<DesiredService>, complete: bool) -> DesiredSnapshot {
    DesiredSnapshot { services, complete }
}

#[tokio::test]
async fn desired_services_round_trip_with_sealed_secrets() {
    let pool = agent_db().await;
    let key = node_key();
    let key_id = key.id().to_owned();
    let cipher = Arc::new(XChaChaCipher::new(key));
    let repo = desired_repo(pool.clone(), cipher.clone());
    let shop = project("shop");
    let api = desired(&shop, "api", "canary-hunter2");
    repo.apply(&snapshot(vec![api.clone()], true))
        .await
        .unwrap();

    let cached = repo.get(api.id()).await.unwrap().unwrap();
    assert_eq!(cached.spec, api.spec, "the definition round-trips exactly");
    assert_eq!(cached.secrets.len(), 2);
    for secret in &cached.secrets {
        let expected = api
            .secrets
            .iter()
            .find(|s| s.scope == secret.scope && s.key == secret.key)
            .unwrap();
        let opened = cipher
            .open(&secret.sealed, &secret.scope.associated_data(&secret.key))
            .unwrap();
        assert_eq!(opened, expected.value, "the sealed value reopens");
        assert_eq!(secret.updated_at, Timestamp::from_millis(1_000));
    }

    // The database never holds the plaintext.
    let rows = sqlx::query("SELECT key_id, ciphertext FROM secrets_cache")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    for row in rows {
        let ciphertext: Vec<u8> = row.get("ciphertext");
        assert!(
            !ciphertext
                .windows(b"canary-hunter2".len())
                .any(|w| w == b"canary-hunter2"),
            "plaintext stored"
        );
        assert_eq!(
            row.get::<String, _>("key_id"),
            key_id,
            "the node key id is recorded"
        );
    }
    let spec: String = sqlx::query_scalar("SELECT spec FROM desired_services")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(!spec.contains("hunter2"), "secrets never go into the spec");
}

#[tokio::test]
async fn a_spec_stored_before_volumes_existed_loads_without_volumes() {
    let pool = agent_db().await;
    let repo = desired_repo(pool.clone(), cipher());
    let api = desired(&project("shop"), "api", "s3cr3t");
    repo.apply(&snapshot(vec![api.clone()], true))
        .await
        .unwrap();
    let spec: String = sqlx::query_scalar("SELECT spec FROM desired_services")
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut json: serde_json::Value = serde_json::from_str(&spec).unwrap();
    assert!(json["service"]["volumes"].is_array());
    assert_eq!(json["service"]["deploy_strategy"], "blue-green");
    json["service"].as_object_mut().unwrap().remove("volumes");
    json["service"]
        .as_object_mut()
        .unwrap()
        .remove("deploy_strategy");
    sqlx::query("UPDATE desired_services SET spec = ?")
        .bind(json.to_string())
        .execute(&pool)
        .await
        .unwrap();

    let cached = repo.get(api.id()).await.unwrap().unwrap();
    assert_eq!(cached.spec.service.volumes, Vec::new());
    assert_eq!(
        cached.spec.service.deploy_strategy,
        DeployStrategy::BlueGreen
    );
    let mut expected = api.spec.service;
    expected.volumes.clear();
    assert_eq!(cached.spec.service, expected);
}

#[tokio::test]
async fn secrets_sealed_by_another_node_key_do_not_open() {
    let pool = agent_db().await;
    let repo = desired_repo(pool, cipher());
    let shop = project("shop");
    let api = desired(&shop, "api", "s3cret");
    repo.apply(&snapshot(vec![api.clone()], false))
        .await
        .unwrap();
    let cached = repo.get(api.id()).await.unwrap().unwrap();
    let secret = &cached.secrets[0];
    assert!(
        cipher()
            .open(&secret.sealed, &secret.scope.associated_data(&secret.key))
            .is_err()
    );
}

#[tokio::test]
async fn a_complete_snapshot_removes_unlisted_services_and_their_secrets() {
    let pool = agent_db().await;
    let repo = desired_repo(pool.clone(), cipher());
    let shop = project("shop");
    let api = desired(&shop, "api", "a");
    let web = desired(&shop, "web", "b");
    repo.apply(&snapshot(vec![api.clone(), web.clone()], true))
        .await
        .unwrap();
    assert_eq!(repo.list().await.unwrap().len(), 2);

    // An upsert keeps what it does not list.
    let mut api2 = api.clone();
    api2.spec.revision = 43;
    api2.secrets.pop();
    repo.apply(&snapshot(vec![api2.clone()], false))
        .await
        .unwrap();
    let names: Vec<_> = repo
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.spec.service.name.to_string())
        .collect();
    assert_eq!(names, ["api", "web"]);
    assert_eq!(
        repo.get(api.id()).await.unwrap().unwrap().secrets.len(),
        1,
        "listed services replace their secrets"
    );

    // A complete snapshot drops `web` and its secrets.
    repo.apply(&snapshot(vec![api2.clone()], true))
        .await
        .unwrap();
    assert!(repo.get(web.id()).await.unwrap().is_none());
    let orphan_secrets: i64 =
        sqlx::query_scalar("SELECT count(*) FROM secrets_cache WHERE service_id = ?")
            .bind(web.id().to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(orphan_secrets, 0);
    assert_eq!(repo.revisions().await.unwrap(), vec![(api.id(), 43)]);

    // An empty complete snapshot clears everything.
    repo.apply(&snapshot(Vec::new(), true)).await.unwrap();
    assert_eq!(repo.list().await.unwrap(), Vec::new());
}

#[tokio::test]
async fn services_can_swap_names_in_one_snapshot() {
    let repo = desired_repo(agent_db().await, cipher());
    let shop = project("shop");
    let mut a = desired(&shop, "a", "x");
    let mut b = desired(&shop, "b", "y");
    repo.apply(&snapshot(vec![a.clone(), b.clone()], true))
        .await
        .unwrap();
    std::mem::swap(&mut a.spec.service.name, &mut b.spec.service.name);
    for s in [&mut a, &mut b] {
        s.spec.domains.clear();
    }
    repo.apply(&snapshot(vec![a.clone(), b.clone()], true))
        .await
        .unwrap();
    assert_eq!(
        repo.get(a.id()).await.unwrap().unwrap().spec.service.name,
        ServiceName::new("b").unwrap()
    );
}

#[tokio::test]
async fn invalid_snapshots_are_rejected_without_changes() {
    let repo = desired_repo(agent_db().await, cipher());
    let shop = project("shop");
    let api = desired(&shop, "api", "a");
    repo.apply(&snapshot(vec![api.clone()], true))
        .await
        .unwrap();

    let mut foreign = desired(&shop, "web", "b");
    foreign.secrets[0].scope = SecretScope::Project(ProjectId::generate());
    let err = repo
        .apply(&snapshot(vec![foreign], true))
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err}");
    assert!(
        repo.get(api.id()).await.unwrap().is_some(),
        "nothing applied"
    );
}

#[tokio::test]
async fn remove_drops_a_service() {
    let repo = desired_repo(agent_db().await, cipher());
    let api = desired(&project("shop"), "api", "a");
    repo.apply(&snapshot(vec![api.clone()], false))
        .await
        .unwrap();
    assert!(repo.remove(api.id()).await.unwrap());
    assert!(!repo.remove(api.id()).await.unwrap());
    assert_eq!(repo.revisions().await.unwrap(), Vec::new());
}

#[tokio::test]
async fn sealed_secrets_survive_a_reopened_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.db");
    let key = MasterKey::generate().unwrap();
    let api = desired(&project("shop"), "api", "persisted");
    {
        let pool = sqlite::open(&path, Schema::Agent, 1).await.unwrap();
        let repo = desired_repo(pool.clone(), Arc::new(XChaChaCipher::new(key.clone())));
        repo.apply(&snapshot(vec![api.clone()], true))
            .await
            .unwrap();
        pool.close().await;
    }
    let pool = sqlite::open(&path, Schema::Agent, 1).await.unwrap();
    let cipher = Arc::new(XChaChaCipher::new(key));
    let repo = desired_repo(pool, cipher.clone());
    let cached = repo.get(api.id()).await.unwrap().unwrap();
    let service_secret = cached
        .secrets
        .iter()
        .find(|s| matches!(s.scope, SecretScope::Service(_)))
        .unwrap();
    let value = cipher
        .open(
            &service_secret.sealed,
            &service_secret.scope.associated_data(&service_secret.key),
        )
        .unwrap();
    assert_eq!(value.expose(), b"persisted");
}

// ---------------------------------------------------------------------------
// Outbox
// ---------------------------------------------------------------------------

fn service_ref() -> ServiceRef {
    ServiceRef {
        id: ServiceId::generate(),
        project: ProjectName::new("shop").unwrap(),
        name: ServiceName::new("api").unwrap(),
    }
}

fn monitor(at: i64) -> OutboxPayload {
    OutboxPayload::Monitor(MonitorEvent::DiskUsage {
        mount: "/".into(),
        used_percent: 91.5,
        threshold: 90.0,
        raised: true,
        at: Timestamp::from_millis(at),
    })
}

fn deployment_snapshot() -> OutboxPayload {
    let release = Release {
        id: ReleaseId::generate(),
        service_id: ServiceId::generate(),
        image: ImageRef::new("ghcr.io/acme/api:2").unwrap(),
        digest: Some(ImageRef::new("ghcr.io/acme/api@sha256:abcd").unwrap()),
        created_at: Timestamp::from_millis(10),
        deployed_at: Some(Timestamp::from_millis(20)),
    };
    let deployment = Deployment {
        id: DeploymentId::generate(),
        service_id: release.service_id,
        release_id: release.id,
        node_id: None,
        rollout_id: None,
        status: DeploymentStatus::Failed,
        trigger: DeployTrigger::Rollback,
        started_at: Timestamp::from_millis(11),
        finished_at: Some(Timestamp::from_millis(19)),
        error: Some("probe failed".into()),
    };
    let events = vec![
        DeploymentEvent {
            deployment_id: deployment.id,
            status: DeploymentStatus::Pulling,
            message: "pulling".into(),
            output: None,
            at: Timestamp::from_millis(12),
        },
        DeploymentEvent {
            deployment_id: deployment.id,
            status: DeploymentStatus::RollingBack,
            message: "probe failed".into(),
            output: Some("listening\npanic: ***".into()),
            at: Timestamp::from_millis(13),
        },
    ];
    OutboxPayload::Deployment(DeploymentSnapshot {
        deployment,
        events,
        release,
    })
}

fn backup_job() -> OutboxPayload {
    let object = |key: &str| StoredObject {
        key: BackupKey::new(key).unwrap(),
        size: 42,
        sha256: "ab".repeat(32),
    };
    let mut job = BackupJob::queued(
        BackupId::generate(),
        ServiceId::generate(),
        JobKind::Restore,
        Timestamp::from_millis(1),
    );
    job.enter(JobPhase::Restoring, Timestamp::from_millis(2));
    job.object = Some(object("a/b.gz"));
    job.safety = Some(SafetyBackup {
        id: BackupId::generate(),
        object: object("a/safety.gz"),
    });
    job.fail("no space", Timestamp::from_millis(3));
    OutboxPayload::BackupJob(job)
}

fn every_monitor_event() -> Vec<OutboxPayload> {
    let at = Timestamp::from_millis(3);
    vec![
        MonitorEvent::HealthChanged {
            service: service_ref(),
            transition: HealthTransition {
                from: HealthState::Healthy,
                to: HealthState::Unhealthy,
                at,
                reason: Some("timeout".into()),
            },
        },
        MonitorEvent::CrashLoopStarted {
            service: service_ref(),
            crashes: 4,
            window: Duration::from_secs(300),
            at,
        },
        MonitorEvent::CrashLoopRecovered {
            service: service_ref(),
            at,
        },
        MonitorEvent::AutoRestarted {
            service: service_ref(),
            attempt: 2,
            error: None,
            at,
        },
        MonitorEvent::Shedding {
            active: true,
            services: vec![service_ref(), service_ref()],
            at,
        },
    ]
    .into_iter()
    .map(OutboxPayload::Monitor)
    .chain([monitor(4), deployment_snapshot(), backup_job()])
    .collect()
}

#[tokio::test]
async fn outbox_payloads_round_trip_in_order() {
    let repo = SqliteOutboxRepository::new(agent_db().await, OutboxBound::default());
    assert_eq!(repo.head().await.unwrap(), OutboxSeq::ZERO);
    let payloads = every_monitor_event();
    let mut seqs = Vec::new();
    for (i, payload) in payloads.iter().enumerate() {
        seqs.push(
            repo.append(payload, Timestamp::from_millis(i64::try_from(i).unwrap()))
                .await
                .unwrap(),
        );
    }
    assert!(seqs.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(repo.head().await.unwrap(), *seqs.last().unwrap());

    let pending = repo.pending(OutboxSeq::ZERO, 100).await.unwrap();
    let read: Vec<_> = pending.iter().map(|e| e.payload.clone()).collect();
    assert_eq!(read, payloads);
    assert_eq!(pending[2].created_at, Timestamp::from_millis(2));

    let page = repo.pending(seqs[1], 2).await.unwrap();
    assert_eq!(
        page.iter().map(|e| e.seq).collect::<Vec<_>>(),
        &seqs[2..4],
        "pending pages after `after`, limited"
    );
}

#[tokio::test]
async fn ack_deletes_up_to_the_sequence_number_and_seq_is_never_reused() {
    let repo = SqliteOutboxRepository::new(agent_db().await, OutboxBound::default());
    let mut seqs = Vec::new();
    for at in 0..5 {
        seqs.push(repo.append(&monitor(at), Timestamp::EPOCH).await.unwrap());
    }
    assert_eq!(repo.ack(seqs[2]).await.unwrap(), 3);
    assert_eq!(repo.count().await.unwrap(), 2);
    let left: Vec<_> = repo
        .pending(OutboxSeq::ZERO, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.seq)
        .collect();
    assert_eq!(left, &seqs[3..]);

    assert_eq!(repo.ack(seqs[4]).await.unwrap(), 2);
    assert_eq!(repo.count().await.unwrap(), 0);
    assert_eq!(repo.head().await.unwrap(), seqs[4], "head survives the ack");
    let next = repo.append(&monitor(9), Timestamp::EPOCH).await.unwrap();
    assert!(next > seqs[4], "sequence numbers are never reused");
    assert_eq!(repo.ack(OutboxSeq::ZERO).await.unwrap(), 0);
}

#[tokio::test]
async fn a_full_outbox_evicts_monitor_events_before_deployments() {
    use OutboxKind::{Deployment as D, Monitor as M};

    let repo = SqliteOutboxRepository::new(agent_db().await, OutboxBound::new(4).unwrap());
    // seq 1: deployment, 2: monitor, 3: deployment, 4: monitor.
    let kinds = [
        deployment_snapshot(),
        monitor(2),
        deployment_snapshot(),
        monitor(4),
    ];
    for payload in &kinds {
        repo.append(payload, Timestamp::EPOCH).await.unwrap();
    }
    let stored = |repo: SqliteOutboxRepository| async move {
        repo.pending(OutboxSeq::ZERO, 100)
            .await
            .unwrap()
            .into_iter()
            .map(|e| (e.seq.get(), e.payload.kind()))
            .collect::<Vec<_>>()
    };

    repo.append(&deployment_snapshot(), Timestamp::EPOCH)
        .await
        .unwrap();
    assert_eq!(
        stored(repo.clone()).await,
        [(1, D), (3, D), (4, M), (5, D)],
        "the oldest monitor event goes first"
    );
    repo.append(&deployment_snapshot(), Timestamp::EPOCH)
        .await
        .unwrap();
    assert_eq!(stored(repo.clone()).await, [(1, D), (3, D), (5, D), (6, D)]);
    repo.append(&monitor(7), Timestamp::EPOCH).await.unwrap();
    assert_eq!(
        stored(repo.clone()).await,
        [(3, D), (5, D), (6, D), (7, M)],
        "deployments go only when no monitor event is left"
    );
    assert_eq!(repo.count().await.unwrap(), 4);
}

#[tokio::test]
async fn an_overfull_outbox_shrinks_to_a_smaller_bound() {
    let pool = agent_db().await;
    let big = SqliteOutboxRepository::new(pool.clone(), OutboxBound::new(10).unwrap());
    for at in 0..6 {
        big.append(&monitor(at), Timestamp::EPOCH).await.unwrap();
    }
    let small = SqliteOutboxRepository::new(pool, OutboxBound::new(3).unwrap());
    let seq = small.append(&monitor(6), Timestamp::EPOCH).await.unwrap();
    let left: Vec<_> = small
        .pending(OutboxSeq::ZERO, 10)
        .await
        .unwrap()
        .into_iter()
        .map(|e| e.seq.get())
        .collect();
    assert_eq!(left, [5, 6, seq.get()]);
}

/// Concurrent appends from several connections of a WAL database (the agent's
/// monitor, deployer and session write at once) all succeed: a deferred
/// transaction that reads before it writes would fail with
/// `SQLITE_BUSY_SNAPSHOT` instead of waiting for the lock.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_appends_on_a_file_database_all_succeed() {
    const WRITERS: i64 = 8;
    const APPENDS: i64 = 25;
    let dir = tempfile::tempdir().unwrap();
    let pool = sqlite::open(&dir.path().join("agent.db"), Schema::Agent, 4)
        .await
        .unwrap();
    // Small enough that every writer also evicts.
    let repo = SqliteOutboxRepository::new(pool, OutboxBound::new(64).unwrap());
    let mut writers = tokio::task::JoinSet::new();
    for writer in 0..WRITERS {
        let repo = repo.clone();
        writers.spawn(async move {
            let mut seqs = Vec::new();
            for i in 0..APPENDS {
                let at = writer * APPENDS + i;
                seqs.push(repo.append(&monitor(at), Timestamp::EPOCH).await?);
            }
            Ok::<_, RepositoryError>(seqs)
        });
    }
    let mut seqs = Vec::new();
    while let Some(result) = writers.join_next().await {
        seqs.extend(result.unwrap().expect("every append succeeds"));
    }
    seqs.sort_unstable();
    seqs.dedup();
    assert_eq!(seqs.len(), usize::try_from(WRITERS * APPENDS).unwrap());
    assert_eq!(repo.count().await.unwrap(), 64);
}

#[tokio::test]
async fn a_corrupt_outbox_payload_is_reported() {
    let pool = agent_db().await;
    sqlx::query(
        "INSERT INTO outbox_events (kind, payload, created_at) VALUES ('monitor', '{}', 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    let repo = SqliteOutboxRepository::new(pool, OutboxBound::default());
    let err = repo.pending(OutboxSeq::ZERO, 1).await.unwrap_err();
    assert!(matches!(err, RepositoryError::Corrupt(_)), "{err}");
}

// ---------------------------------------------------------------------------
// Applied commands
// ---------------------------------------------------------------------------

fn command(at: i64, outcome: &[u8]) -> AppliedCommand {
    AppliedCommand {
        id: CommandId::generate(),
        kind: "deploy".into(),
        outcome: outcome.to_vec(),
        applied_at: Timestamp::from_millis(at),
    }
}

#[tokio::test]
async fn a_command_is_recorded_once() {
    let repo = SqliteAppliedCommandRepository::new(agent_db().await);
    // Opaque bytes, including NUL and invalid UTF-8.
    let first = command(10, &[0, 159, 146, 150, 255]);
    assert!(repo.record(&first).await.unwrap());
    let mut replay = first.clone();
    replay.outcome = b"other".to_vec();
    assert!(
        !repo.record(&replay).await.unwrap(),
        "a duplicate is refused"
    );
    assert_eq!(repo.get(first.id).await.unwrap(), Some(first));
    assert_eq!(repo.get(CommandId::generate()).await.unwrap(), None);
}

#[tokio::test]
async fn prune_forgets_old_commands() {
    let repo = SqliteAppliedCommandRepository::new(agent_db().await);
    let old = command(10, b"ok");
    let edge = command(20, b"ok");
    let new = command(30, b"ok");
    for c in [&old, &edge, &new] {
        repo.record(c).await.unwrap();
    }
    assert_eq!(repo.prune(Timestamp::from_millis(20)).await.unwrap(), 1);
    assert!(repo.get(old.id).await.unwrap().is_none());
    assert!(repo.get(edge.id).await.unwrap().is_some());
    assert!(repo.get(new.id).await.unwrap().is_some());
}

#[tokio::test]
async fn migration_keeps_applied_commands_written_before_it() {
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
    // Apply migrations 0001–0004 by hand, insert a legacy row, then migrate.
    for file in [
        include_str!("../migrations/agent/0001_agent_schema.sql"),
        include_str!("../migrations/agent/0002_service_instances.sql"),
        include_str!("../migrations/agent/0003_metric_rollups_index.sql"),
        include_str!("../migrations/agent/0004_shed_state.sql"),
    ] {
        sqlx::raw_sql(file).execute(&pool).await.unwrap();
    }
    let id = CommandId::generate();
    sqlx::query(
        "INSERT INTO applied_commands (command_id, kind, applied_at) VALUES (?, 'stop', 5)",
    )
    .bind(id.to_string())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(include_str!("../migrations/agent/0005_remote.sql"))
        .execute(&pool)
        .await
        .unwrap();
    let outcome: Vec<u8> =
        sqlx::query_scalar("SELECT outcome FROM applied_commands WHERE command_id = ?")
            .bind(id.to_string())
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(outcome, b"ok");
}

// ---------------------------------------------------------------------------
// Identity
// ---------------------------------------------------------------------------

#[tokio::test]
async fn identity_is_saved_and_replaced() {
    let store = SqliteIdentityStore::new(agent_db().await);
    assert_eq!(store.load().await.unwrap(), None);
    let mut identity = AgentIdentity {
        node_id: NodeId::generate(),
        control_plane_url: "https://cp.example.com:8444".into(),
        ca_fingerprint: "ab".repeat(32),
    };
    store.save(&identity).await.unwrap();
    assert_eq!(store.load().await.unwrap().as_ref(), Some(&identity));
    identity.node_id = NodeId::generate();
    store.save(&identity).await.unwrap();
    assert_eq!(store.load().await.unwrap(), Some(identity));
}

// ---------------------------------------------------------------------------
// Mirrored deployments and releases
// ---------------------------------------------------------------------------

#[tokio::test]
async fn deployment_and_release_repositories_work_against_agent_db() {
    let pool = agent_db().await;
    let releases = SqliteReleaseRepository::new(pool.clone());
    let deployments = SqliteDeploymentRepository::new(pool);
    // No foreign keys: the service does not need to exist locally.
    let service = ServiceId::generate();
    let release = Release::new(
        ReleaseId::generate(),
        service,
        ImageRef::new("ghcr.io/acme/api:1").unwrap(),
        Timestamp::from_millis(1),
    );
    releases.insert(&release).await.unwrap();
    let mut deployment = Deployment {
        id: DeploymentId::generate(),
        service_id: service,
        release_id: release.id,
        node_id: None,
        rollout_id: None,
        status: DeploymentStatus::Queued,
        trigger: DeployTrigger::Webhook,
        started_at: Timestamp::from_millis(2),
        finished_at: None,
        error: None,
    };
    deployments.insert(&deployment).await.unwrap();

    // The node-local deploy lock holds.
    let mut second = deployment.clone();
    second.id = DeploymentId::generate();
    assert!(matches!(
        deployments.insert(&second).await,
        Err(RepositoryError::Conflict(_))
    ));

    let event = DeploymentEvent {
        deployment_id: deployment.id,
        status: DeploymentStatus::Pulling,
        message: "pulling".into(),
        output: Some("tail of the output".into()),
        at: Timestamp::from_millis(3),
    };
    deployments.append_event(&event).await.unwrap();
    deployment.status = DeploymentStatus::Succeeded;
    deployment.finished_at = Some(Timestamp::from_millis(4));
    deployments.update(&deployment).await.unwrap();
    releases
        .mark_deployed(
            release.id,
            Some(ImageRef::new("ghcr.io/acme/api@sha256:ef").unwrap()),
            Timestamp::from_millis(4),
        )
        .await
        .unwrap();

    assert_eq!(
        deployments.get(deployment.id).await.unwrap(),
        Some(deployment.clone())
    );
    assert_eq!(deployments.events(deployment.id).await.unwrap(), [event]);
    assert_eq!(deployments.list_active().await.unwrap(), Vec::new());
    assert_eq!(
        deployments.list_by_service(service, 5).await.unwrap().len(),
        1
    );
    assert_eq!(releases.list_deployed(service, 5).await.unwrap().len(), 1);
    assert_eq!(releases.retained_images(5).await.unwrap().len(), 2);
    assert_eq!(releases.images_of_service(service).await.unwrap().len(), 2);
}

/// An agent downgraded to a version without paths reads the same file: it must
/// not find a domain with a path among the whole hosts.
#[tokio::test]
async fn domains_with_a_path_are_stored_apart() {
    let pool = agent_db().await;
    let repo = desired_repo(pool.clone(), Arc::new(XChaChaCipher::new(node_key())));
    let mut api = desired(&project("shop"), "api", "x");
    let host = api.spec.domains[0].clone();
    api.spec.domains.push(ServiceDomain {
        id: DomainId::generate(),
        hostname: Hostname::new("shop.example").unwrap(),
        path: Some("/api".parse().unwrap()),
        ..host.clone()
    });
    repo.apply(&snapshot(vec![api.clone()], true))
        .await
        .unwrap();
    assert_eq!(repo.list().await.unwrap()[0].spec, api.spec);

    let stored: String = sqlx::query_scalar("SELECT spec FROM desired_services")
        .fetch_one(&pool)
        .await
        .unwrap();
    let mut stored: serde_json::Value = serde_json::from_str(&stored).unwrap();
    let hosts = stored["domains"].as_array().unwrap();
    assert_eq!(hosts.len(), 1, "{hosts:?}");
    assert_eq!(hosts[0]["hostname"], host.hostname.as_str());
    assert_eq!(stored["path_domains"][0]["path"], "/api");

    // A spec stored before paths existed.
    stored.as_object_mut().unwrap().remove("path_domains");
    sqlx::query("UPDATE desired_services SET spec = ?")
        .bind(stored.to_string())
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(repo.list().await.unwrap()[0].spec.domains, [host]);
}
