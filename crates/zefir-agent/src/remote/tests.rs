//! Tests of a remote node's autonomy against in-memory Docker/Caddy/prober
//! doubles, an in-memory `agent.db` and a [`ManualClock`].
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteAppliedCommandRepository, SqliteBackupJobRepository,
    SqliteDeploymentRepository, SqliteDesiredStateRepository, SqliteInstanceRepository,
    SqliteOutboxRepository, SqliteReleaseRepository,
};
use zefir_domain::backup::{
    BackupKey, DatabaseAccess, DatabaseEngine, DatabaseIdent, RunBackup, S3Access, S3Addressing,
    S3Location, StorageTarget,
};
use zefir_domain::naming::ResourceNaming;
use zefir_domain::ports::{
    AppliedCommandRepository, BackupJobRepository as _, Clock as _, DeploymentRepository,
    DesiredStateRepository, ManualClock, MockBackupStores, MockContainerExec, OutboxRepository,
    ReleaseRepository, SecretCipher,
};
use zefir_domain::ports::{
    ContainerSpec, ContainerState, Labels, NetworkAttachment, RestartPolicy,
};
use zefir_domain::{
    AppliedCommand, BackupDestinationId, BackupId, CommandId, DeployTrigger, Deployment,
    DeploymentEvent, DeploymentId, DeploymentSnapshot, DeploymentStatus, DesiredSecret,
    DesiredSnapshot, DomainId, EnvKey, EnvVars, Exposure, Hostname, ImageRef, OutboxBound,
    OutboxPayload, OutboxSeq, Project, ProjectId, ProjectName, RegistryAuth, RegistryHost, Release,
    ReleaseId, SecretRef, SecretScope, SecretValue, Service, ServiceDomain, ServiceId, ServiceName,
    Timestamp,
};

use super::{
    CommandExecutor, ExecutorPorts, LocalWorkloads, OutboxBackupReporter,
    OutboxDeploymentRepository, StreamLink, recover_interrupted,
};
use crate::backup::{BackupPorts, BackupRunner};
use crate::monitor::WorkloadSource as _;
use crate::node::NodeOps;
use crate::testing::{FakeProber, FakeProxy, FakeRuntime, OpLog};
use crate::wire::{
    Command, CommandKind, FromProto as _, PlainDefinition, Reply, ReplyResult, proto,
};
use crate::{
    AgentError, DeployOptions, DeployPorts, Deployer, PullPolicy, ServiceDefinition, ServiceManager,
};

pub(super) const SECRET: &str = "postgres://u:hunter2@db/app";

/// A remote node wired like the agent binary will wire it: every repository
/// lives in `agent.db`, deployments go through the outbox decorator and secrets
/// are sealed with the node key.
pub(super) struct Node {
    pub(super) ops_log: OpLog,
    pub(super) runtime: Arc<FakeRuntime>,
    pub(super) clock: Arc<ManualClock>,
    pub(super) cipher: Arc<XChaChaCipher>,
    pub(super) desired: Arc<SqliteDesiredStateRepository>,
    pub(super) applied: Arc<SqliteAppliedCommandRepository>,
    pub(super) outbox: Arc<SqliteOutboxRepository>,
    pub(super) releases: Arc<SqliteReleaseRepository>,
    pub(super) deployments: Arc<OutboxDeploymentRepository>,
    pub(super) link: StreamLink,
    pub(super) ops: NodeOps,
    manager: ServiceManager,
    pub(super) executor: CommandExecutor,
}

fn options() -> DeployOptions {
    DeployOptions {
        pull_policy: PullPolicy::IfMissing,
        readiness_timeout: Duration::from_millis(300),
        probe_interval: Duration::from_millis(1),
        drain_delay: Duration::from_millis(1),
        retained_releases: 5,
    }
}

pub(super) async fn node() -> Node {
    node_on(sqlite::open_in_memory(Schema::Agent).await.unwrap())
}

/// A node on `db`, a migrated `agent.db`.
pub(super) fn node_on(db: sqlx::SqlitePool) -> Node {
    let ops_log = OpLog::default();
    let runtime = Arc::new(FakeRuntime::new(Arc::clone(&ops_log)));
    let proxy = Arc::new(FakeProxy::new(Arc::clone(&ops_log)));
    let prober = Arc::new(FakeProber::new(Arc::clone(&runtime)));
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_000)));
    let cipher = Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap()));

    let desired = Arc::new(SqliteDesiredStateRepository::new(
        db.clone(),
        cipher.clone(),
        clock.clone(),
    ));
    let applied = Arc::new(SqliteAppliedCommandRepository::new(db.clone()));
    let outbox = Arc::new(SqliteOutboxRepository::new(
        db.clone(),
        OutboxBound::default(),
    ));
    let releases = Arc::new(SqliteReleaseRepository::new(db.clone()));
    // Every outbox writer goes through the session's link, which wakes the
    // session after each append.
    let link = StreamLink::new(outbox.clone(), clock.clone());
    let deployments = Arc::new(OutboxDeploymentRepository::new(
        Arc::new(SqliteDeploymentRepository::new(db.clone())),
        releases.clone(),
        link.outbox(),
        clock.clone(),
    ));
    let manager = ServiceManager::new(
        runtime.clone(),
        proxy,
        Arc::new(SqliteInstanceRepository::new(db)),
        ResourceNaming::default(),
    );
    let deployer = Deployer::new(
        manager.clone(),
        DeployPorts {
            prober,
            cipher: cipher.clone(),
            releases: releases.clone(),
            deployments: deployments.clone(),
            clock: clock.clone(),
        },
        options(),
    );
    let ops = NodeOps::new(deployer, manager.clone());
    let executor = CommandExecutor::new(
        ops.clone(),
        ExecutorPorts {
            desired: desired.clone(),
            applied: applied.clone(),
            deployments: deployments.clone(),
            releases: releases.clone(),
            clock: clock.clone(),
        },
    );
    Node {
        ops_log,
        runtime,
        clock,
        cipher,
        desired,
        applied,
        outbox,
        releases,
        deployments,
        link,
        ops,
        manager,
        executor,
    }
}

impl Node {
    /// A second executor over the same `agent.db`, as after an agent restart.
    pub(super) fn restarted_executor(&self) -> CommandExecutor {
        CommandExecutor::new(
            self.ops.clone(),
            ExecutorPorts {
                desired: self.desired.clone(),
                applied: self.applied.clone(),
                deployments: self.deployments.clone(),
                releases: self.releases.clone(),
                clock: self.clock.clone(),
            },
        )
    }

    pub(super) fn take_ops(&self) -> Vec<String> {
        std::mem::take(&mut *self.ops_log.lock().unwrap())
    }

    fn workloads(&self) -> LocalWorkloads {
        LocalWorkloads::new(self.desired.clone())
    }

    /// Every deployment snapshot in the outbox, in order.
    async fn snapshots(&self) -> Vec<DeploymentSnapshot> {
        self.outbox
            .pending(OutboxSeq::ZERO, 1_000)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|entry| match entry.payload {
                OutboxPayload::Deployment(snapshot) => Some(snapshot),
                OutboxPayload::Monitor(_) | OutboxPayload::BackupJob(_) => None,
            })
            .collect()
    }

    /// Opens a sealed secret of a built definition.
    fn open(&self, definition: &ServiceDefinition, key: &str) -> String {
        let key = EnvKey::new(key).unwrap();
        let secret = &definition.secrets[&key];
        let value = self
            .cipher
            .open(&secret.sealed, &secret.scope.associated_data(&key))
            .unwrap();
        String::from_utf8(value.expose().to_vec()).unwrap()
    }
}

pub(super) fn project(name: &str) -> Project {
    Project::new(
        ProjectId::generate(),
        ProjectName::new(name).unwrap(),
        Timestamp::EPOCH,
    )
}

/// A public `api` service on port 8080 with one domain and a service-scoped
/// `DATABASE_URL` secret, in plaintext as the Control Plane sends it.
pub(super) fn plain(project: &Project, name: &str) -> PlainDefinition {
    let mut service = Service::new(
        ServiceId::generate(),
        project.id,
        ServiceName::new(name).unwrap(),
        ImageRef::new("acme/api:1").unwrap(),
        Timestamp::from_millis(500),
    );
    service.exposure = Exposure::Public {
        port: NonZeroU16::new(8080).unwrap(),
    };
    let key = EnvKey::new("DATABASE_URL").unwrap();
    service.secrets = vec![SecretRef { key: key.clone() }];
    let domains = vec![ServiceDomain {
        id: DomainId::generate(),
        service_id: service.id,
        hostname: Hostname::new(format!("{name}.example")).unwrap(),
        path: None,
        created_at: Timestamp::EPOCH,
    }];
    let secrets = vec![DesiredSecret {
        scope: SecretScope::Service(service.id),
        key,
        value: SecretValue::new(SECRET),
    }];
    PlainDefinition {
        project: project.clone(),
        service,
        domains,
        secrets,
    }
}

pub(super) fn release(definition: &PlainDefinition, image: &str) -> Release {
    Release::new(
        ReleaseId::generate(),
        definition.service.id,
        ImageRef::new(image).unwrap(),
        Timestamp::from_millis(1_000),
    )
}

pub(super) fn queued(release: &Release) -> Deployment {
    Deployment {
        id: DeploymentId::generate(),
        service_id: release.service_id,
        release_id: release.id,
        node_id: None,
        rollout_id: None,
        status: DeploymentStatus::Queued,
        trigger: DeployTrigger::Webhook,
        started_at: Timestamp::from_millis(1_000),
        finished_at: None,
        error: None,
    }
}

pub(super) fn command(kind: CommandKind) -> Command {
    Command {
        id: CommandId::generate(),
        deadline: Timestamp::from_millis(60_000),
        kind,
    }
}

pub(super) fn deploy_command(definition: &PlainDefinition, image: &str) -> (Command, Deployment) {
    let release = release(definition, image);
    let deployment = queued(&release);
    let command = command(CommandKind::Deploy {
        deployment: deployment.clone(),
        release,
        definition: definition.clone(),
        registry_auth: None,
    });
    (command, deployment)
}

pub(super) fn decode(reply: proto::Reply) -> ReplyResult {
    Reply::from_proto(reply).unwrap().result
}

pub(super) fn deployed(reply: proto::Reply) -> Deployment {
    match decode(reply) {
        ReplyResult::Deployment(deployment) => deployment,
        other => panic!("expected a deployment, got {other:?}"),
    }
}

pub(super) fn count(ops: &[String], prefix: &str) -> usize {
    ops.iter().filter(|op| op.starts_with(prefix)).count()
}

// --- Idempotent commands -----------------------------------------------------

#[tokio::test]
async fn a_deploy_pulls_with_its_registry_credential_and_never_stores_it() {
    let n = node().await;
    let definition = plain(&project("shop"), "api");
    let image = "ghcr.io/acme/api:1";
    let auth = RegistryAuth {
        host: RegistryHost::new("ghcr.io").unwrap(),
        username: "acme-bot".to_owned(),
        password: SecretValue::new("ghp_executor-canary"),
    };
    n.runtime
        .state
        .lock()
        .unwrap()
        .private_images
        .insert(image.to_owned(), auth.clone());
    let (mut deploy, _) = deploy_command(&definition, image);
    let CommandKind::Deploy { registry_auth, .. } = &mut deploy.kind else {
        unreachable!()
    };
    *registry_auth = Some(auth.clone());

    let done = deployed(n.executor.execute(deploy.clone()).await);
    assert_eq!(done.status, DeploymentStatus::Succeeded, "{done:?}");
    assert_eq!(n.runtime.state.lock().unwrap().pull_auths, [Some(auth)]);

    // Neither the applied-command record nor the desired state holds it.
    let record = n.applied.get(deploy.id).await.unwrap().unwrap();
    let canary = b"ghp_executor-canary";
    assert!(!record.outcome.windows(canary.len()).any(|w| w == canary));
    let cached = format!("{:?}", n.desired.list().await.unwrap());
    assert!(!cached.contains("ghp_executor-canary") && !cached.contains("acme-bot"));
}

#[tokio::test]
async fn a_replayed_command_returns_the_stored_reply_without_running_again() {
    let n = node().await;
    let definition = plain(&project("shop"), "api");
    let (deploy, _) = deploy_command(&definition, "acme/api:1");

    let first = n.executor.execute(deploy.clone()).await;
    let done = deployed(first.clone());
    assert_eq!(done.status, DeploymentStatus::Succeeded, "{done:?}");
    assert!(count(&n.take_ops(), "create ") > 0);

    // The same command id again, on this executor and after a restart.
    let replay = n.executor.execute(deploy.clone()).await;
    let after_restart = n.restarted_executor().execute(deploy.clone()).await;
    assert_eq!(replay, first, "the stored reply, byte for byte");
    assert_eq!(after_restart, first);
    assert_eq!(n.take_ops(), Vec::<String>::new(), "nothing ran again");
    assert_eq!(
        n.deployments
            .list_by_service(definition.service.id, 10)
            .await
            .unwrap()
            .len(),
        1
    );

    let record = n.applied.get(deploy.id).await.unwrap().unwrap();
    assert_eq!(record.kind, "deploy");
    assert_eq!(record.applied_at, n.clock.now());
}

#[tokio::test]
async fn concurrent_deliveries_of_one_command_run_it_once() {
    let n = node().await;
    let definition = plain(&project("shop"), "api");
    let (deploy, _) = deploy_command(&definition, "acme/api:1");
    n.executor.execute(deploy).await;
    n.take_ops();

    let restart = command(CommandKind::Restart(definition));
    let (a, b) = tokio::join!(
        n.executor.execute(restart.clone()),
        n.executor.execute(restart.clone()),
    );
    assert_eq!(a, b);
    assert!(matches!(decode(a), ReplyResult::Ok));
    let ops = n.take_ops();
    assert_eq!(count(&ops, "stop "), 1, "{ops:#?}");
    assert_eq!(count(&ops, "start "), 1, "{ops:#?}");
}

#[tokio::test]
async fn failures_are_recorded_and_replayed_as_replies() {
    let n = node().await;
    let definition = plain(&project("shop"), "api");
    let restart = command(CommandKind::Restart(definition.clone()));

    let first = n.executor.execute(restart.clone()).await;
    match decode(first.clone()) {
        ReplyResult::Error(AgentError::NotDeployed(_)) => {}
        other => panic!("expected NotDeployed, got {other:?}"),
    }
    assert!(n.applied.get(restart.id).await.unwrap().is_some());

    // The service gets deployed meanwhile: the replay still answers the
    // recorded failure instead of restarting it.
    let (deploy, _) = deploy_command(&definition, "acme/api:1");
    n.executor.execute(deploy).await;
    n.take_ops();
    assert_eq!(n.executor.execute(restart).await, first);
    assert_eq!(n.take_ops(), Vec::<String>::new());
}

#[tokio::test]
async fn applied_commands_are_pruned_after_the_retention() {
    let n = node().await;
    let definition = plain(&project("shop"), "api");
    let (deploy, _) = deploy_command(&definition, "acme/api:1");
    n.executor.execute(deploy).await;
    let restart = command(CommandKind::Restart(definition));
    n.executor.execute(restart.clone()).await;
    n.take_ops();

    n.clock.advance(AppliedCommand::RETENTION);
    assert_eq!(
        n.executor.prune().await.unwrap(),
        0,
        "exactly 7 days is kept"
    );
    assert!(n.applied.get(restart.id).await.unwrap().is_some());

    n.clock.advance(Duration::from_millis(1));
    assert_eq!(n.executor.prune().await.unwrap(), 2);
    assert_eq!(n.applied.get(restart.id).await.unwrap(), None);

    // Forgotten: a (very) late replay runs again.
    n.executor.execute(restart).await;
    assert_eq!(count(&n.take_ops(), "start "), 1);
}

#[tokio::test]
async fn a_finished_deployment_is_answered_as_it_is() {
    let n = node().await;
    let definition = plain(&project("shop"), "api");
    let (deploy, deployment) = deploy_command(&definition, "acme/api:1");
    let done = deployed(n.executor.execute(deploy.clone()).await);
    n.take_ops();

    // The same deployment under a new command id (the record was pruned or the
    // Control Plane retried after its own restart).
    let retry = Command {
        id: CommandId::generate(),
        ..deploy
    };
    assert_eq!(deployed(n.executor.execute(retry).await), done);
    assert_eq!(n.take_ops(), Vec::<String>::new());

    // A deployment that is not queued is refused without touching the node.
    let release = release(&definition, "acme/api:2");
    let mut pulling = queued(&release);
    pulling.status = DeploymentStatus::Pulling;
    let refused = command(CommandKind::Deploy {
        deployment: pulling,
        release,
        definition,
        registry_auth: None,
    });
    assert!(matches!(
        decode(n.executor.execute(refused).await),
        ReplyResult::Error(AgentError::Invalid(_))
    ));
    assert_eq!(n.take_ops(), Vec::<String>::new());
    assert_eq!(
        n.deployments
            .get(deployment.id)
            .await
            .unwrap()
            .unwrap()
            .status,
        DeploymentStatus::Succeeded
    );
}

#[tokio::test]
async fn recovering_an_unknown_deployment_is_refused() {
    let n = node().await;
    let definition = plain(&project("shop"), "api");
    let release = release(&definition, "acme/api:1");
    let recover = command(CommandKind::Recover {
        deployment: queued(&release),
        definition,
    });
    match decode(n.executor.execute(recover).await) {
        ReplyResult::Error(AgentError::Invalid(err)) => {
            assert!(err.reason.contains("not known"), "{err}");
        }
        other => panic!("expected Invalid, got {other:?}"),
    }
}

#[tokio::test]
async fn commands_keep_their_definition_in_the_desired_state() {
    let n = node().await;
    let definition = plain(&project("shop"), "api");
    let (deploy, _) = deploy_command(&definition, "acme/api:1");
    n.executor.execute(deploy).await;

    // The deployed container got the secret the command carried, re-sealed with
    // the node key on the way.
    let cached = n.desired.get(definition.service.id).await.unwrap().unwrap();
    assert_eq!(cached.spec.revision, 500, "the service's updated_at");
    let built = n
        .workloads()
        .definition(definition.service.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(n.open(&built, "DATABASE_URL"), SECRET);
    let containers = n.runtime.names();
    let live = n.runtime.container(&containers[0]).unwrap();
    assert!(
        live.spec
            .env
            .iter()
            .any(|(k, v)| k.as_str() == "DATABASE_URL" && v == SECRET)
    );

    // A newer definition replaces the cached one.
    let mut newer = definition.clone();
    newer.service.updated_at = Timestamp::from_millis(900);
    newer.secrets[0].value = SecretValue::new("rotated");
    let reply = n
        .executor
        .execute(command(CommandKind::SyncRoute(newer)))
        .await;
    assert!(matches!(decode(reply), ReplyResult::Ok));
    let cached = n.desired.get(definition.service.id).await.unwrap().unwrap();
    assert_eq!(cached.spec.revision, 900);
    let built = n
        .workloads()
        .definition(definition.service.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(n.open(&built, "DATABASE_URL"), "rotated");

    // Remove drops the containers, then the service from the desired state.
    let reply = n
        .executor
        .execute(command(CommandKind::Remove(definition.clone())))
        .await;
    assert!(matches!(decode(reply), ReplyResult::Ok));
    assert_eq!(n.runtime.names(), Vec::<String>::new());
    assert_eq!(n.desired.get(definition.service.id).await.unwrap(), None);
}

#[tokio::test]
async fn a_complete_snapshot_removes_the_services_it_no_longer_lists() {
    let n = node().await;
    let shop = project("shop");
    let kept = plain(&shop, "kept");
    let moved = plain(&shop, "moved");
    let deploying = plain(&shop, "deploying");
    for definition in [&kept, &moved] {
        let (deploy, _) = deploy_command(definition, "acme/api:1");
        assert_eq!(
            deployed(n.executor.execute(deploy).await).status,
            DeploymentStatus::Succeeded
        );
    }
    // A deployment of `deploying` is queued on this node, not started yet.
    let release = release(&deploying, "acme/api:1");
    n.releases.insert(&release).await.unwrap();
    n.deployments.insert(&queued(&release)).await.unwrap();
    n.desired
        .apply(&DesiredSnapshot {
            services: vec![deploying.clone().into_desired(500)],
            complete: false,
        })
        .await
        .unwrap();
    // A container Zefir does not manage (no service label).
    n.runtime.insert(
        ContainerSpec {
            name: "postgres".to_owned(),
            image: ImageRef::new("postgres:16").unwrap(),
            cmd: None,
            env: EnvVars::new(),
            labels: Labels::new(),
            networks: vec![NetworkAttachment {
                network: "bridge".into(),
                aliases: vec![],
            }],
            published_ports: vec![],
            mounts: vec![],
            volumes: vec![],
            restart_policy: RestartPolicy::UnlessStopped,
            stop_grace: Duration::from_secs(10),
            memory_limit_bytes: None,
        },
        ContainerState::Running,
    );
    let containers = |name: &str| {
        n.runtime
            .names()
            .into_iter()
            .filter(|c| c.contains(name))
            .count()
    };
    assert_eq!(containers("moved"), 1);
    n.take_ops();

    // An upsert removes nothing.
    let removed = n
        .executor
        .apply_snapshot(&DesiredSnapshot {
            services: vec![kept.clone().into_desired(500)],
            complete: false,
        })
        .await
        .unwrap();
    assert_eq!(removed, Vec::<ServiceId>::new());
    assert_eq!(containers("moved"), 1);

    // The complete snapshot lists `kept` only: `moved` is removed, the
    // service being deployed and the unmanaged container stay.
    let removed = n
        .executor
        .apply_snapshot(&DesiredSnapshot {
            services: vec![kept.clone().into_desired(500)],
            complete: true,
        })
        .await
        .unwrap();
    assert_eq!(removed, [moved.service.id]);
    assert_eq!(containers("moved"), 0);
    assert_eq!(containers("kept"), 1);
    assert!(n.runtime.container("postgres").is_some());
    assert_eq!(n.desired.get(moved.service.id).await.unwrap(), None);
    assert!(n.desired.get(kept.service.id).await.unwrap().is_some());
    assert!(n.desired.get(deploying.service.id).await.unwrap().is_some());
    assert!(
        n.take_ops().iter().all(|op| !op.contains("postgres")),
        "the unmanaged container is never touched"
    );

    // An invalid snapshot changes nothing.
    let err = n
        .executor
        .apply_snapshot(&DesiredSnapshot {
            services: vec![
                kept.clone().into_desired(500),
                kept.clone().into_desired(500),
            ],
            complete: true,
        })
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Invalid(_)), "{err}");
    assert_eq!(containers("kept"), 1);
}

#[tokio::test]
async fn an_invalid_definition_is_refused_before_anything_is_stored() {
    let n = node().await;
    let mut definition = plain(&project("shop"), "api");
    definition.service.project_id = ProjectId::generate();
    let reply = n
        .executor
        .execute(command(CommandKind::Start(definition.clone())))
        .await;
    assert!(matches!(
        decode(reply),
        ReplyResult::Error(AgentError::Invalid(_))
    ));
    assert_eq!(n.desired.get(definition.service.id).await.unwrap(), None);
    assert_eq!(n.take_ops(), Vec::<String>::new());
}

// --- Outbox ------------------------------------------------------------------

#[tokio::test]
async fn every_deployment_change_writes_a_full_snapshot() {
    let n = node().await;
    let definition = plain(&project("shop"), "api");
    let release = release(&definition, "acme/api:1");
    n.releases.insert(&release).await.unwrap();
    let mut deployment = queued(&release);

    n.deployments.insert(&deployment).await.unwrap();
    let event = DeploymentEvent {
        deployment_id: deployment.id,
        status: DeploymentStatus::Queued,
        message: "queued".to_owned(),
        output: None,
        at: n.clock.now(),
    };
    n.deployments.append_event(&event).await.unwrap();
    n.clock.advance(Duration::from_secs(1));
    deployment
        .transition(DeploymentStatus::Pulling, n.clock.now(), None)
        .unwrap();
    n.deployments.update(&deployment).await.unwrap();

    let snapshots = n.snapshots().await;
    assert_eq!(snapshots.len(), 3, "insert, event, update");
    assert!(snapshots.iter().all(|s| s.release == release));
    assert_eq!(snapshots[0].deployment.status, DeploymentStatus::Queued);
    assert_eq!(snapshots[0].events, []);
    assert_eq!(snapshots[1].events, std::slice::from_ref(&event));
    assert_eq!(snapshots[2].deployment, deployment);
    assert_eq!(snapshots[2].events, [event]);

    let entries = n.outbox.pending(OutboxSeq::ZERO, 10).await.unwrap();
    assert_eq!(entries[2].created_at, n.clock.now());

    // Reads write nothing.
    n.deployments.get(deployment.id).await.unwrap();
    n.deployments.list_active().await.unwrap();
    n.deployments.events(deployment.id).await.unwrap();
    assert_eq!(n.outbox.count().await.unwrap(), 3);
}

#[tokio::test]
async fn a_deployment_without_its_release_cannot_be_snapshotted() {
    let n = node().await;
    let definition = plain(&project("shop"), "api");
    let deployment = queued(&release(&definition, "acme/api:1"));
    let err = n.deployments.insert(&deployment).await.unwrap_err();
    assert!(err.to_string().contains("release"), "{err}");
    assert_eq!(n.outbox.count().await.unwrap(), 0);
}

#[tokio::test]
async fn the_last_snapshot_of_a_deployment_carries_its_final_state() {
    let n = node().await;
    let definition = plain(&project("shop"), "api");
    let (deploy, deployment) = deploy_command(&definition, "acme/api:1");
    let done = deployed(n.executor.execute(deploy).await);

    let snapshots = n.snapshots().await;
    assert!(snapshots.len() > 2, "one per change");
    assert!(snapshots.iter().all(|s| s.deployment.id == deployment.id));
    let last = snapshots.last().unwrap();
    assert_eq!(last.deployment, done);
    assert_eq!(last.events, n.deployments.events(done.id).await.unwrap());
    assert_eq!(last.release.deployed_at, Some(n.clock.now()));
}

// --- Local workloads ---------------------------------------------------------

#[tokio::test]
async fn local_workloads_are_built_from_the_desired_state_and_its_secrets() {
    let n = node().await;
    let shop = project("shop");
    let mut api = plain(&shop, "api");
    // A project secret overridden by the service, one inherited from the
    // project and one the service does not reference.
    api.service.secrets.push(SecretRef {
        key: EnvKey::new("REGION").unwrap(),
    });
    let project_secret = |key: &str, value: &str| DesiredSecret {
        scope: SecretScope::Project(shop.id),
        key: EnvKey::new(key).unwrap(),
        value: SecretValue::new(value),
    };
    api.secrets
        .push(project_secret("DATABASE_URL", "project-wide"));
    api.secrets.push(project_secret("REGION", "eu"));
    api.secrets.push(project_secret("UNUSED", "nope"));
    let mut worker = plain(&shop, "worker");
    worker.service.exposure = Exposure::Internal;
    worker.domains.clear();
    n.desired
        .apply(&DesiredSnapshot {
            services: vec![api.clone().into_desired(1), worker.clone().into_desired(2)],
            complete: true,
        })
        .await
        .unwrap();

    let services = n.workloads().services().await.unwrap();
    let names: Vec<_> = services.iter().map(|d| d.service.name.as_str()).collect();
    assert_eq!(names, ["api", "worker"]);
    let built = &services[0];
    assert_eq!(built.project, api.project);
    assert_eq!(built.service, api.service);
    assert_eq!(built.domains, api.domains);
    let keys: Vec<_> = built.secrets.keys().map(EnvKey::as_str).collect();
    assert_eq!(keys, ["DATABASE_URL", "REGION"], "unreferenced dropped");
    assert_eq!(n.open(built, "DATABASE_URL"), SECRET, "the service wins");
    assert_eq!(n.open(built, "REGION"), "eu");
    assert!(built.validate().is_ok());
    assert_eq!(services[1].domains, Vec::<ServiceDomain>::new());

    let workloads = n.workloads();
    let one = workloads.definition(worker.service.id).await.unwrap();
    assert_eq!(one.unwrap().service, worker.service);
    assert!(
        workloads
            .definition(ServiceId::generate())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn local_workloads_are_empty_without_a_desired_state() {
    let n = node().await;
    assert!(n.workloads().services().await.unwrap().is_empty());
}

// --- Startup recovery --------------------------------------------------------

/// Records a deployment of `definition` interrupted in `status`.
async fn interrupted(
    n: &Node,
    definition: &PlainDefinition,
    status: DeploymentStatus,
) -> Deployment {
    let release = release(definition, "acme/api:2");
    n.releases.insert(&release).await.unwrap();
    let mut deployment = queued(&release);
    n.deployments.insert(&deployment).await.unwrap();
    for step in [
        DeploymentStatus::Pulling,
        DeploymentStatus::StartingCandidate,
        DeploymentStatus::Probing,
    ] {
        deployment.transition(step, n.clock.now(), None).unwrap();
        if step == status {
            break;
        }
    }
    n.deployments.update(&deployment).await.unwrap();
    deployment
}

#[tokio::test]
async fn interrupted_deployments_are_recovered_at_startup() {
    let n = node().await;
    let shop = project("shop");
    let api = plain(&shop, "api");
    let (deploy, _) = deploy_command(&api, "acme/api:1");
    deployed(n.executor.execute(deploy).await);
    let live = n.runtime.names();

    let cut_short = interrupted(&n, &api, DeploymentStatus::Probing).await;
    // A deployment of a service this node no longer holds is left alone.
    let gone = plain(&shop, "gone");
    let orphaned = interrupted(&n, &gone, DeploymentStatus::Pulling).await;
    let before = n.outbox.count().await.unwrap();
    n.take_ops();

    let recovered = recover_interrupted(n.deployments.as_ref(), &n.workloads(), &n.ops)
        .await
        .unwrap();

    assert_eq!(recovered, 1);
    let done = n.deployments.get(cut_short.id).await.unwrap().unwrap();
    assert_eq!(done.status, DeploymentStatus::Failed);
    assert_eq!(
        done.error.as_deref(),
        Some("interrupted by an agent restart")
    );
    assert_eq!(n.runtime.names(), live, "the live container keeps serving");
    assert_eq!(n.deployments.list_active().await.unwrap(), [orphaned]);

    // The Control Plane learns the outcome from the outbox.
    assert!(n.outbox.count().await.unwrap() > before);
    let last = n.snapshots().await.pop().unwrap();
    assert_eq!(last.deployment, done);
}

#[tokio::test]
async fn startup_recovery_with_nothing_interrupted_does_nothing() {
    let n = node().await;
    let recovered = recover_interrupted(n.deployments.as_ref(), &n.workloads(), &n.ops)
        .await
        .unwrap();
    assert_eq!(recovered, 0);
    assert_eq!(n.take_ops(), Vec::<String>::new());
    assert_eq!(n.outbox.count().await.unwrap(), 0);
}

// --- Backups -------------------------------------------------------------------

#[tokio::test]
async fn a_backup_command_starts_one_job_and_its_credential_is_never_stored() {
    let db = sqlite::open_in_memory(Schema::Agent).await.unwrap();
    let n = node_on(db.clone());
    let jobs = Arc::new(SqliteBackupJobRepository::new(db.clone()));
    let backups = BackupRunner::new(
        n.manager.clone(),
        BackupPorts {
            exec: Arc::new(MockContainerExec::new()),
            stores: Arc::new(MockBackupStores::new()),
            jobs: jobs.clone(),
            reporter: Arc::new(OutboxBackupReporter::new(n.link.outbox(), n.clock.clone())),
            cipher: n.cipher.clone(),
            workloads: Arc::new(n.workloads()),
            clock: n.clock.clone(),
        },
    );
    let executor = CommandExecutor::new(
        n.ops.clone().with_backups(Arc::new(backups)),
        ExecutorPorts {
            desired: n.desired.clone(),
            applied: n.applied.clone(),
            deployments: n.deployments.clone(),
            releases: n.releases.clone(),
            clock: n.clock.clone(),
        },
    );
    let run = RunBackup {
        id: BackupId::generate(),
        access: DatabaseAccess {
            engine: DatabaseEngine::Postgres,
            database: Some(DatabaseIdent::new("app").unwrap()),
            username: DatabaseIdent::new("app").unwrap(),
            password_key: EnvKey::new("DATABASE_URL").unwrap(),
        },
        key: BackupKey::new("shop/db/app/1.pgdump.gz").unwrap(),
        target: StorageTarget::S3(S3Access {
            id: BackupDestinationId::generate(),
            location: S3Location {
                endpoint: "https://s3.example.com".into(),
                region: "auto".into(),
                bucket: "backups".into(),
                prefix: None,
                access_key_id: "AKID".into(),
                addressing: S3Addressing::Path,
            },
            secret_key: SecretValue::new("s3-canary"),
        }),
        previous_size: None,
    };
    let definition = plain(&project("shop"), "db");
    let kind = CommandKind::RunBackup {
        run: run.clone(),
        definition,
    };
    // The same job in two commands, as after a lost reply.
    for _ in 0..2 {
        let reply = decode(executor.execute(command(kind.clone())).await);
        assert!(matches!(reply, ReplyResult::Ok), "{reply:?}");
    }
    let stored = jobs.unfinished().await.unwrap();
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].job.id, run.id);
    let reported = n.outbox.pending(OutboxSeq::ZERO, 10).await.unwrap();
    assert_eq!(reported.len(), 1);
    assert_eq!(
        reported[0].payload,
        OutboxPayload::BackupJob(stored[0].job.clone())
    );

    for table in ["backup_jobs", "applied_commands", "outbox_events"] {
        let columns: Vec<String> = sqlx::query_scalar("SELECT name FROM pragma_table_info(?)")
            .bind(table)
            .fetch_all(&db)
            .await
            .unwrap();
        for column in columns {
            let leaked: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT count(*) FROM {table} WHERE instr(CAST({column} AS TEXT), 's3-canary')"
            )))
            .fetch_one(&db)
            .await
            .unwrap();
            assert_eq!(leaked, 0, "{table}.{column}");
        }
    }
}

// --- Self-update ---------------------------------------------------------------

fn v(version: &str) -> zefir_domain::update::Version {
    zefir_domain::update::Version::parse(version).unwrap()
}

#[tokio::test]
async fn update_agent_requests_versions_up_to_the_control_plane_s() {
    let n = node().await;
    let dir = tempfile::tempdir().unwrap();
    let request = dir.path().join("request");
    let executor = n
        .restarted_executor()
        .with_self_update(request.clone(), v("0.2.0"));
    let update = |version: &str| command(CommandKind::UpdateAgent(v(version)));

    // No `Welcome` with a version yet: refused.
    let reply = decode(executor.execute(update("0.3.0")).await);
    assert!(
        matches!(&reply, ReplyResult::Error(AgentError::Unavailable(m)) if m.contains("version")),
        "{reply:?}"
    );
    executor.set_control_version(Some(v("0.3.0")));
    for refused in ["0.4.0", "0.2.0", "0.1.0"] {
        let reply = decode(executor.execute(update(refused)).await);
        assert!(
            matches!(reply, ReplyResult::Error(AgentError::Invalid(_))),
            "{refused}: {reply:?}"
        );
        assert!(!request.exists(), "{refused}");
    }
    let reply = decode(executor.execute(update("0.3.0")).await);
    assert!(matches!(reply, ReplyResult::Ok), "{reply:?}");
    assert_eq!(std::fs::read_to_string(&request).unwrap(), "0.3.0\n");
    assert_eq!(
        n.take_ops(),
        Vec::<String>::new(),
        "no container is touched"
    );
}

#[tokio::test]
async fn update_agent_without_the_updater_units_is_unavailable() {
    let n = node().await;
    n.executor.set_control_version(Some(v("9.0.0")));
    let reply = decode(
        n.executor
            .execute(command(CommandKind::UpdateAgent(v("0.3.0"))))
            .await,
    );
    assert!(
        matches!(&reply, ReplyResult::Error(AgentError::Unavailable(m)) if m.contains("install.sh")),
        "{reply:?}"
    );
}

#[tokio::test]
async fn an_agent_restart_leaves_running_services_alone() {
    let n = node().await;
    let api = plain(&project("shop"), "api");
    let (deploy, _) = deploy_command(&api, "acme/api:1");
    deployed(n.executor.execute(deploy).await);
    let live = n.runtime.names();
    n.take_ops();

    // A new process over the same agent.db (the updater restarted the agent).
    let _executor = n.restarted_executor();
    let recovered = recover_interrupted(n.deployments.as_ref(), &n.workloads(), &n.ops)
        .await
        .unwrap();
    assert_eq!(recovered, 0);
    assert_eq!(n.runtime.names(), live, "the container keeps running");
    assert_eq!(
        n.take_ops(),
        Vec::<String>::new(),
        "nothing is stopped or recreated"
    );
}
