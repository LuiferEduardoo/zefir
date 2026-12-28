//! The fleet server with real agent sessions over an in-memory duplex: node
//! liveness, admission, the progress sink and its alerts, a Control Plane
//! restart in the middle of a deployment, and a command re-sent after a
//! reconnect that the agent executes once.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use tonic::Code;
use zefir_agent::AgentError;
use zefir_agent::wire::{AgentMessage, CommandKind, ControlMessage, PlainDefinition};
use zefir_control::agent::NodeAgent as _;
use zefir_control::fleet::DesiredSource;
use zefir_domain::backup::{
    BACKUPS_CAPABILITY, BackupJob, BackupKey, BackupKind, BackupRecord, DatabaseAccess,
    DatabaseEngine, DatabaseIdent, DeleteBackup, DestinationRef, JobKind, JobStatus, StorageTarget,
    StoredObject,
};
use zefir_domain::ports::{
    AlertQuery, Clock as _, DeploymentRepository as _, DesiredStateRepository as _,
    NodeRepository as _,
};
use zefir_domain::{
    AlertKind, BackupId, DeploymentStatus, DesiredSecret, DesiredSnapshot, EnvKey, NodeId,
    NodeName, NodeStatus, OutboxEntry, OutboxPayload, OutboxSeq, ProjectName, SecretValue,
    ServiceId, ServiceName, Timestamp,
};

use support::{Cp, CpDb, Fleet, ScriptedAgent, WAIT, eventually, fleet_config};

async fn status(cp: &CpDb, node: NodeId) -> NodeStatus {
    cp.nodes.get(node).await.unwrap().unwrap().status
}

#[tokio::test]
async fn sessions_write_liveness_to_the_nodes_table() {
    let fleet = Fleet::start().await;
    let db = &fleet.cp.db;
    let record = db.nodes.get(fleet.node.id).await.unwrap().unwrap();
    assert_eq!(record.status, NodeStatus::Online);
    assert!(record.last_seen_at.is_some());
    // The version from `Hello` is recorded.
    assert_eq!(record.agent_version.as_deref(), Some("1.2.3"));
    // Heartbeats reach the monitoring hub under the node's name.
    eventually("the hub to see the node", || async {
        fleet
            .cp
            .hub
            .nodes()
            .iter()
            .any(|(name, _)| *name == fleet.node.name)
    })
    .await;

    // Heartbeats refresh `last_seen_at` on the Control Plane clock.
    fleet.cp.clock.advance(Duration::from_secs(60));
    let later = fleet.cp.clock.now();
    eventually("a heartbeat to refresh last_seen_at", || async {
        db.nodes
            .get(fleet.node.id)
            .await
            .unwrap()
            .unwrap()
            .last_seen_at
            == Some(later)
    })
    .await;

    fleet.remote.stop();
    eventually("the node to go offline", || async {
        status(db, fleet.node.id).await == NodeStatus::Offline
    })
    .await;
    assert!(!fleet.cp.fleet.is_connected(fleet.node.id));
    let definition = db.service("api").await;
    let err = fleet.agent().start(definition.clone()).await.unwrap_err();
    assert_eq!(err.to_string(), "node `edge-1` is offline");
    // A command that was never sent is told apart from one whose outcome
    // arrives later: nothing ran on the node.
    assert!(matches!(err, AgentError::Offline(_)), "{err:?}");
    let request = db.queue(&definition, "acme/api:1").await;
    let err = fleet.agent().deploy(request).await.unwrap_err();
    assert!(matches!(err, AgentError::Offline(_)), "{err:?}");
}

#[tokio::test]
async fn a_disconnected_node_reconnects() {
    let fleet = Fleet::start().await;
    assert!(fleet.cp.fleet.disconnect(fleet.node.id));
    // The agent reconnects with backoff and is welcomed again.
    eventually("the node to reconnect", || async {
        fleet.cp.fleet.is_connected(fleet.node.id)
    })
    .await;
    let health = fleet.agent().health().await.unwrap_err();
    assert!(matches!(health, AgentError::Unavailable(_)), "{health:?}");
    assert_eq!(
        status(&fleet.cp.db, fleet.node.id).await,
        NodeStatus::Online
    );
}

#[tokio::test]
async fn unknown_revoked_and_incompatible_agents_are_refused() {
    let fleet = Fleet::start().await;
    let network = &fleet.network;

    let unknown = ScriptedAgent::connect(network, NodeId::generate(), "1.0.0")
        .await
        .err()
        .unwrap();
    assert_eq!(unknown.code(), Code::PermissionDenied);

    let other = fleet.cp.db.node("edge-2").await;
    let incompatible = ScriptedAgent::connect(network, other.id, "2.0.0")
        .await
        .err()
        .unwrap();
    assert_eq!(incompatible.code(), Code::FailedPrecondition);
    // Refused before `Welcome`: the node never went online.
    assert_eq!(status(&fleet.cp.db, other.id).await, NodeStatus::Pending);

    sqlx::query("UPDATE nodes SET status = 'revoked' WHERE id = ?")
        .bind(other.id.to_string())
        .execute(&fleet.cp.db.pool)
        .await
        .unwrap();
    let revoked = ScriptedAgent::connect(network, other.id, "1.0.0")
        .await
        .err()
        .unwrap();
    assert_eq!(revoked.code(), Code::PermissionDenied);

    // The local node's agent is embedded: it never connects over gRPC.
    let local = fleet
        .cp
        .db
        .nodes
        .register_local(&NodeName::new("main").unwrap(), "1.0.0", Timestamp::EPOCH)
        .await
        .unwrap();
    let impostor = ScriptedAgent::connect(network, local.node.id, "1.0.0")
        .await
        .err()
        .unwrap();
    assert_eq!(impostor.code(), Code::PermissionDenied);
}

#[tokio::test]
async fn a_new_session_replaces_the_open_one() {
    let fleet = Fleet::start().await;
    let node = fleet.cp.db.node("edge-2").await;
    let mut first = ScriptedAgent::connect(&fleet.network, node.id, "1.4.0")
        .await
        .unwrap();
    assert!(matches!(first.recv().await, ControlMessage::Welcome(_)));
    let mut second = ScriptedAgent::connect(&fleet.network, node.id, "1.4.0")
        .await
        .unwrap();
    assert!(matches!(second.recv().await, ControlMessage::Welcome(_)));

    // The first stream is closed; the node stays online with the second.
    let ended = tokio::time::timeout(WAIT, first.inbound.message())
        .await
        .unwrap()
        .unwrap();
    assert!(ended.is_none());
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(status(&fleet.cp.db, node.id).await, NodeStatus::Online);
    assert!(fleet.cp.fleet.is_connected(node.id));
}

#[tokio::test]
async fn queries_time_out_when_the_agent_does_not_answer() {
    let dir = tempfile::TempDir::new().unwrap();
    let network = Arc::new(support::Network::default());
    let db = CpDb::open(&dir).await;
    let node = db.node("edge-1").await;
    let mut config = fleet_config();
    config.query_timeout = Duration::from_millis(100);
    let cp = Cp::start(&db, &network, config, None);
    let mut agent = ScriptedAgent::connect(&network, node.id, "1.0.0")
        .await
        .unwrap();
    assert!(matches!(agent.recv().await, ControlMessage::Welcome(_)));

    let err = cp
        .fleet
        .agent(node.id, node.name.clone())
        .health()
        .await
        .unwrap_err();
    assert_eq!(err.to_string(), "node `edge-1` did not answer within 100ms");
    // The query did reach the agent.
    assert!(matches!(agent.recv().await, ControlMessage::Query(_)));
}

#[tokio::test]
async fn backup_commands_only_go_to_agents_that_know_them() {
    let dir = tempfile::TempDir::new().unwrap();
    let network = Arc::new(support::Network::default());
    let db = CpDb::open(&dir).await;
    let node = db.node("edge-1").await;
    let mut config = fleet_config();
    config.command_timeout = Duration::from_millis(100);
    let cp = Cp::start(&db, &network, config, None);
    let remote = cp.fleet.agent(node.id, node.name.clone());
    let delete = DeleteBackup {
        key: BackupKey::new("shop/db/app/1.pgdump.gz").unwrap(),
        target: StorageTarget::Local,
    };
    assert!(!remote.supports_backups());
    let err = remote.delete_backup(delete.clone()).await.unwrap_err();
    assert!(matches!(err, AgentError::Offline(_)), "{err:?}");

    let mut old = ScriptedAgent::connect(&network, node.id, "1.0.0")
        .await
        .unwrap();
    assert!(matches!(old.recv().await, ControlMessage::Welcome(_)));
    assert!(!remote.supports_backups());
    let err = remote.delete_backup(delete.clone()).await.unwrap_err();
    assert_eq!(
        err.to_string(),
        "the agent of node `edge-1` cannot back up databases: update it"
    );

    let mut new = ScriptedAgent::connect_with(&network, node.id, "1.0.0", &[BACKUPS_CAPABILITY])
        .await
        .unwrap();
    assert!(matches!(new.recv().await, ControlMessage::Welcome(_)));
    assert!(remote.supports_backups());
    // Nobody answers, but the command arrives.
    remote.delete_backup(delete.clone()).await.unwrap_err();
    let ControlMessage::Command(command) = new.recv().await else {
        panic!("a command");
    };
    assert_eq!(command.kind, CommandKind::DeleteBackup(delete));
}

#[tokio::test]
async fn backup_reports_reach_the_history_before_they_are_acknowledged() {
    let dir = tempfile::TempDir::new().unwrap();
    let network = Arc::new(support::Network::default());
    let db = CpDb::open(&dir).await;
    let node = db.node("edge-1").await;
    let _cp = Cp::start(&db, &network, fleet_config(), None);
    let records = support::backup_ports(&db.pool).records;
    let key = BackupKey::new("shop/db/app/1.pgdump.gz").unwrap();
    let mut job = BackupJob::queued(
        BackupId::generate(),
        ServiceId::generate(),
        JobKind::Backup,
        Timestamp::EPOCH,
    );
    let record = BackupRecord {
        id: job.id,
        kind: BackupKind::Manual,
        policy_id: None,
        service_id: job.service_id,
        project: ProjectName::new("shop").unwrap(),
        service: ServiceName::new("db").unwrap(),
        node_id: node.id,
        access: DatabaseAccess {
            engine: DatabaseEngine::Postgres,
            database: Some(DatabaseIdent::new("app").unwrap()),
            username: DatabaseIdent::new("app").unwrap(),
            password_key: EnvKey::new("POSTGRES_PASSWORD").unwrap(),
        },
        destination: DestinationRef::Local,
        key: key.clone(),
        status: JobStatus::Queued,
        phase: None,
        size: None,
        sha256: None,
        error: None,
        source_id: None,
        requested_by: None,
        created_at: Timestamp::EPOCH,
        dispatched_at: None,
        started_at: None,
        finished_at: None,
        delete_requested_at: None,
        delete_error: None,
    };
    assert!(records.insert(&record).await.unwrap());
    job.object = Some(StoredObject {
        key,
        size: 7,
        sha256: "ab".repeat(32),
    });
    job.succeed(Timestamp::from_millis(5));

    let mut agent = ScriptedAgent::connect_with(&network, node.id, "1.0.0", &[BACKUPS_CAPABILITY])
        .await
        .unwrap();
    assert!(matches!(agent.recv().await, ControlMessage::Welcome(_)));
    // The second is a job this Control Plane does not know: acknowledged, so
    // the node stops sending it.
    let mut unknown = job.clone();
    unknown.id = BackupId::generate();
    for (seq, job) in [(1, job.clone()), (2, unknown)] {
        agent.send(AgentMessage::Outbox(OutboxEntry {
            seq: OutboxSeq::new(seq),
            created_at: Timestamp::EPOCH,
            payload: OutboxPayload::BackupJob(job),
        }));
        let ControlMessage::Ack { up_to } = agent.recv().await else {
            panic!("an ack");
        };
        assert_eq!(up_to, OutboxSeq::new(seq));
    }
    let stored = records.get(job.id).await.unwrap().unwrap();
    assert_eq!(stored.status, JobStatus::Succeeded);
    assert_eq!(stored.size, Some(7));
}

#[tokio::test]
async fn a_failed_remote_deploy_raises_one_alert_naming_the_node() {
    let fleet = Fleet::start().await;
    let db = &fleet.cp.db;
    let definition = db.service("api").await;
    fleet
        .remote
        .fakes
        .prober
        .unhealthy_images
        .lock()
        .unwrap()
        .insert("acme/api:9".to_owned());
    let request = db.queue(&definition, "acme/api:9").await;
    let id = request.deployment.id;

    let done = fleet.agent().deploy(request).await.unwrap();
    assert_eq!(done.status, DeploymentStatus::Failed);
    db.wait_status(id, DeploymentStatus::Failed).await;
    eventually("the outbox to be acknowledged", || async {
        fleet.remote.unacknowledged().await == 0
    })
    .await;

    let alerts = fleet
        .cp
        .hub
        .alerts(AlertQuery {
            limit: 10,
            before: None,
            open_only: false,
        })
        .await
        .unwrap();
    let failures: Vec<_> = alerts
        .iter()
        .filter(|r| r.alert.kind == AlertKind::DeployFailed)
        .collect();
    assert_eq!(failures.len(), 1, "{alerts:?}");
    assert_eq!(failures[0].alert.node.as_ref(), Some(&fleet.node.name));
    assert_eq!(
        failures[0].alert.service.as_ref().map(|s| s.name.as_str()),
        Some("api")
    );

    // A replayed snapshot (the agent re-flushes on its next session) neither
    // changes the record nor alerts again.
    assert!(fleet.cp.fleet.disconnect(fleet.node.id));
    fleet.connected().await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let again = fleet
        .cp
        .hub
        .alerts(AlertQuery {
            limit: 10,
            before: None,
            open_only: false,
        })
        .await
        .unwrap();
    assert_eq!(again.len(), alerts.len());
}

#[tokio::test]
async fn a_cp_restart_mid_deploy_is_caught_up_by_the_outbox() {
    let mut fleet = Fleet::start().await;
    let definition = fleet.cp.db.service("api").await;
    let request = fleet.cp.db.queue(&definition, "acme/api:1").await;
    let id = request.deployment.id;

    // The deployment stops at its readiness probe.
    fleet.remote.fakes.probe_gate.close();
    let agent = fleet.agent();
    let deploy = tokio::spawn(async move { agent.deploy(request).await });
    fleet.remote.fakes.probe_gate.held().await;
    fleet.cp.db.wait_status(id, DeploymentStatus::Probing).await;

    // The Control Plane restarts: the waiting call learns the node is gone.
    fleet.restart_cp();
    let err = tokio::time::timeout(WAIT, deploy)
        .await
        .unwrap()
        .unwrap()
        .unwrap_err();
    assert_eq!(
        err.to_string(),
        "node disconnected; the outcome is reported on reconnect"
    );
    assert!(matches!(err, AgentError::Unavailable(_)), "sent: {err:?}");

    // The node reconnects to the new Control Plane and finishes; its outbox
    // brings `cp.db` up to date.
    fleet.connected().await;
    fleet.remote.fakes.probe_gate.open();
    fleet
        .cp
        .db
        .wait_status(id, DeploymentStatus::Succeeded)
        .await;
    // The final event follows the status in the next snapshot.
    eventually("the final event in cp.db", || async {
        let events = fleet.cp.db.deployments.events(id).await.unwrap();
        events.last().map(|e| e.status) == Some(DeploymentStatus::Succeeded)
    })
    .await;
    let events = fleet.cp.db.deployments.events(id).await.unwrap();
    let statuses: Vec<_> = events.iter().map(|e| e.status).collect();
    assert!(
        statuses.contains(&DeploymentStatus::Probing),
        "{statuses:?}"
    );
    assert_eq!(statuses.last(), Some(&DeploymentStatus::Succeeded));
    // Each event is recorded once, even though snapshots were sent again.
    let mut unique = events.clone();
    unique.dedup();
    assert_eq!(unique.len(), events.len());
    eventually("the outbox to be acknowledged", || async {
        fleet.remote.unacknowledged().await == 0
    })
    .await;
    eventually("the node to be online", || async {
        status(&fleet.cp.db, fleet.node.id).await == NodeStatus::Online
    })
    .await;
}

#[tokio::test]
async fn a_command_resent_after_a_reconnect_runs_once() {
    let fleet = Fleet::start().await;
    let db = &fleet.cp.db;
    let definition = db.service("api").await;
    let request = db.queue(&definition, "acme/api:1").await;
    let definition = request.definition.clone();
    fleet.agent().deploy(request).await.unwrap();

    // `sync_route` stops while publishing the route; the session drops.
    fleet.remote.fakes.take_ops();
    fleet.remote.fakes.proxy_gate.close();
    let agent = fleet.agent();
    let sync = tokio::spawn(async move { agent.sync_route(definition).await });
    fleet.remote.fakes.proxy_gate.held().await;
    assert!(fleet.cp.fleet.disconnect(fleet.node.id));

    // The agent reconnects and the command is delivered again with its id:
    // the agent joins the running execution instead of starting another.
    fleet.connected().await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    fleet.remote.fakes.proxy_gate.open();
    tokio::time::timeout(WAIT, sync)
        .await
        .unwrap()
        .unwrap()
        .unwrap();

    let routes: Vec<_> = fleet
        .remote
        .fakes
        .take_ops()
        .into_iter()
        .filter(|op| op.starts_with("route "))
        .collect();
    assert_eq!(routes.len(), 1, "{routes:?}");
    // One applied-command record: the second delivery was not a new command.
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM applied_commands WHERE kind = 'sync_route'")
            .fetch_one(&fleet.remote.db)
            .await
            .unwrap();
    assert_eq!(recorded, 1);
}

/// Sends one desired service after every `Welcome`.
struct OneService(DesiredSnapshot);

#[async_trait]
impl DesiredSource for OneService {
    async fn snapshot(&self, _node: NodeId) -> Result<Option<DesiredSnapshot>, String> {
        Ok(Some(self.0.clone()))
    }
}

#[tokio::test]
async fn the_desired_state_is_sent_after_welcome() {
    let dir = tempfile::TempDir::new().unwrap();
    let db = CpDb::open(&dir).await;
    let definition = db.service("api").await;
    let desired = DesiredSnapshot {
        services: vec![
            PlainDefinition {
                project: definition.project.clone(),
                service: definition.service.clone(),
                domains: definition.domains.clone(),
                secrets: vec![DesiredSecret {
                    scope: zefir_domain::SecretScope::Service(definition.service.id),
                    key: zefir_domain::EnvKey::new("DATABASE_URL").unwrap(),
                    value: SecretValue::new(support::SECRET),
                }],
            }
            .into_desired(7),
        ],
        complete: true,
    };
    let fleet = Fleet::start_with(fleet_config(), Some(Arc::new(OneService(desired)))).await;
    let service = definition.service.id;
    eventually("the node to cache the desired state", || async {
        fleet
            .remote
            .desired
            .revisions()
            .await
            .unwrap()
            .contains(&(service, 7))
    })
    .await;
}
