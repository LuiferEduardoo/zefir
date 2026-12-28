//! The idempotent executor of the Control Plane's commands.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use prost::Message as _;
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};
use zefir_domain::ports::{
    AppliedCommandRepository, Clock, DeploymentRepository, DesiredStateRepository,
    ReleaseRepository, RepositoryError,
};
use zefir_domain::update::Version;
use zefir_domain::{
    AppliedCommand, CommandId, Deployment, DeploymentStatus, DesiredSnapshot, RegistryAuth,
    Release, ServiceId, ValidationError,
};

use super::LocalWorkloads;
use crate::node::NodeOps;
use crate::wire::{
    Command, CommandKind, IntoProto as _, PlainDefinition, Reply, ReplyResult, RequestId, proto,
};
use crate::{AgentError, DeployRequest, ServiceDefinition};

/// The ports a [`CommandExecutor`] needs besides the node's [`NodeOps`].
#[derive(Clone)]
pub struct ExecutorPorts {
    /// The node's desired state: command definitions are upserted into it, which
    /// re-seals their secrets with the node key.
    pub desired: Arc<dyn DesiredStateRepository>,
    /// The record of applied commands.
    pub applied: Arc<dyn AppliedCommandRepository>,
    /// The node's deployments: the same (outbox-decorated) repository as the
    /// deployer's.
    pub deployments: Arc<dyn DeploymentRepository>,
    /// The node's releases: the same repository as the deployer's.
    pub releases: Arc<dyn ReleaseRepository>,
    /// Timestamps of applied commands and the pruning cutoff.
    pub clock: Arc<dyn Clock>,
}

/// A command being applied: callers with the same id share its reply.
type InFlight = Arc<OnceCell<proto::Reply>>;

/// Applies the Control Plane's [`Command`]s on this node, each [`CommandId`] at
/// most once.
///
/// The reply of every command (including a failure) is encoded as a protocol
/// `Reply` and recorded under its id before it is returned. A replayed id, after
/// a reconnect or concurrently with the first delivery, gets the recorded reply
/// and nothing runs again. Records older than
/// [`AppliedCommand::RETENTION`] are dropped by [`Self::prune`]. A reply that
/// cannot be recorded is still returned (and logged); a later replay of that id
/// runs the command again, which every command tolerates (a finished deployment
/// is answered from its record).
///
/// Definitions carried by commands have plaintext secrets: they are upserted
/// into the desired state (sealing the secrets with the node key) and read back
/// sealed, so the node keeps running the latest definition while the Control
/// Plane is away. `Remove` drops the service from the desired state once its
/// containers are gone. A `Deploy`'s registry credential is never stored:
/// it lives in memory for the deployment (the record keeps replies only), and
/// so does the credential of a backup's destination.
pub struct CommandExecutor {
    ops: NodeOps,
    workloads: LocalWorkloads,
    ports: ExecutorPorts,
    in_flight: Mutex<HashMap<CommandId, InFlight>>,
    self_update: Option<SelfUpdate>,
}

/// What `UpdateAgent` needs on this node (see `docs/updates.md`): the request
/// file its privileged updater watches, this agent's version, and the Control
/// Plane's version from the last `Welcome` (an agent never updates past it).
#[derive(Debug)]
struct SelfUpdate {
    request_file: PathBuf,
    current: Version,
    control: Mutex<Option<Version>>,
}

impl std::fmt::Debug for CommandExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CommandExecutor")
            .field("ops", &self.ops)
            .finish_non_exhaustive()
    }
}

impl CommandExecutor {
    /// Applies commands with `ops`.
    #[must_use]
    pub fn new(ops: NodeOps, ports: ExecutorPorts) -> Self {
        Self {
            ops,
            workloads: LocalWorkloads::new(Arc::clone(&ports.desired)),
            ports,
            in_flight: Mutex::new(HashMap::new()),
            self_update: None,
        }
    }

    /// Accepts `UpdateAgent` by writing `request_file` (the node runs the
    /// updater units); `current` is this agent's version. Without it,
    /// `UpdateAgent` answers "unavailable".
    #[must_use]
    pub fn with_self_update(mut self, request_file: PathBuf, current: Version) -> Self {
        self.self_update = Some(SelfUpdate {
            request_file,
            current,
            control: Mutex::new(None),
        });
        self
    }

    /// Remembers the Control Plane's version from its `Welcome`.
    pub fn set_control_version(&self, version: Option<Version>) {
        if let Some(update) = &self.self_update {
            *update
                .control
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = version;
        }
    }

    /// `UpdateAgent`: checks the version (newer than this agent, not newer
    /// than the Control Plane) and asks the node's updater for it.
    fn request_update(&self, version: &Version) -> Result<(), AgentError> {
        let update = self.self_update.as_ref().ok_or_else(|| {
            AgentError::Unavailable(
                "self-update is not set up on this node: run install.sh once more".to_owned(),
            )
        })?;
        let refuse = |reason: String| {
            AgentError::Invalid(ValidationError::new(
                "update version",
                version.to_string(),
                reason,
            ))
        };
        if *version <= update.current {
            return Err(refuse(format!(
                "is not newer than this agent ({})",
                update.current
            )));
        }
        let control = update
            .control
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        match control {
            None => {
                return Err(AgentError::Unavailable(
                    "the control plane did not report its version".to_owned(),
                ));
            }
            Some(control) if *version > control => {
                return Err(refuse(format!(
                    "is newer than the control plane ({control})"
                )));
            }
            Some(_) => {}
        }
        zefir_adapters::update::write_request(&update.request_file, version).map_err(|err| {
            AgentError::Unavailable(format!(
                "cannot write the update request {}: {err}",
                update.request_file.display()
            ))
        })?;
        info!(version = %version, "update requested from the node's updater");
        Ok(())
    }

    /// Applies `command` unless its id was already applied, and returns its
    /// reply (the recorded one for a replay). Never fails: errors are replies.
    pub async fn execute(&self, command: Command) -> proto::Reply {
        let id = command.id;
        let cell = Arc::clone(
            self.in_flight
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(id)
                .or_default(),
        );
        let reply = cell.get_or_init(|| self.apply_once(command)).await.clone();
        let mut in_flight = self
            .in_flight
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if in_flight.get(&id).is_some_and(|c| Arc::ptr_eq(c, &cell)) {
            in_flight.remove(&id);
        }
        reply
    }

    /// Forgets the commands applied before [`AppliedCommand::prune_cutoff`];
    /// returns how many were removed.
    ///
    /// # Errors
    ///
    /// The repository's error.
    pub async fn prune(&self) -> Result<u64, AgentError> {
        let cutoff = AppliedCommand::prune_cutoff(self.ports.clock.now());
        Ok(self.ports.applied.prune(cutoff).await?)
    }

    /// Runs [`Self::prune`] now and then every `every` until `shutdown`. Failures
    /// are logged and retried at the next tick.
    pub async fn prune_periodically(&self, every: Duration, shutdown: CancellationToken) {
        let mut ticks = tokio::time::interval(every);
        ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = ticks.tick() => {}
            }
            match self.prune().await {
                Ok(0) => {}
                Ok(removed) => debug!(removed, "pruned applied commands"),
                Err(err) => warn!(error = %err, "could not prune applied commands"),
            }
        }
    }

    /// Returns the recorded reply of `command`, or applies it and records the
    /// reply. Runs at most once at a time per id (see [`Self::execute`]).
    async fn apply_once(&self, command: Command) -> proto::Reply {
        let request_id = RequestId::from(command.id);
        match self.ports.applied.get(command.id).await {
            Ok(Some(applied)) => {
                debug!(command = %command.id, kind = %applied.kind, "replayed command");
                return proto::Reply::decode(applied.outcome.as_slice()).unwrap_or_else(|err| {
                    error_reply(
                        request_id,
                        AgentError::Repository(RepositoryError::Corrupt(format!(
                            "applied command {}: {err}",
                            command.id
                        ))),
                    )
                });
            }
            Ok(None) => {}
            // Never run a command whose record cannot be read: it may have run.
            Err(err) => return error_reply(request_id, err.into()),
        }

        let kind = command.kind.name();
        let result = self
            .apply(command.kind)
            .await
            .unwrap_or_else(ReplyResult::Error);
        let reply = Reply { request_id, result }.into_proto();
        let record = AppliedCommand {
            id: command.id,
            kind: kind.to_owned(),
            outcome: reply.encode_to_vec(),
            applied_at: self.ports.clock.now(),
        };
        match self.ports.applied.record(&record).await {
            Ok(true) => {}
            Ok(false) => warn!(command = %command.id, "command was already recorded"),
            Err(err) => warn!(command = %command.id, error = %err, "could not record command"),
        }
        reply
    }

    async fn apply(&self, kind: CommandKind) -> Result<ReplyResult, AgentError> {
        let ops = &self.ops;
        Ok(match kind {
            CommandKind::Deploy {
                deployment,
                release,
                definition,
                registry_auth,
            } => ReplyResult::Deployment(
                self.deploy(deployment, release, definition, registry_auth)
                    .await?,
            ),
            CommandKind::Recover {
                deployment,
                definition,
            } => ReplyResult::Deployment(self.recover(deployment, definition).await?),
            CommandKind::Start(definition) => {
                ops.start(self.definition(definition).await?).await?;
                ReplyResult::Ok
            }
            CommandKind::Stop(definition) => {
                ops.stop(self.definition(definition).await?).await?;
                ReplyResult::Ok
            }
            CommandKind::Restart(definition) => {
                ops.restart(self.definition(definition).await?).await?;
                ReplyResult::Ok
            }
            CommandKind::SyncRoute(definition) => {
                ops.sync_route(self.definition(definition).await?).await?;
                ReplyResult::Ok
            }
            CommandKind::Remove(definition) => {
                self.remove(definition).await?;
                ReplyResult::Ok
            }
            CommandKind::SetShedPolicy(policy) => {
                ReplyResult::ShedStatus(ops.set_shed_policy(policy).await?)
            }
            CommandKind::ResetShedPolicy => ReplyResult::ShedStatus(ops.reset_shed_policy().await?),
            CommandKind::ReleaseAllShed => ReplyResult::ShedStatus(ops.release_all_shed().await?),
            CommandKind::PauseShedding(paused) => {
                ReplyResult::ShedStatus(ops.pause_shedding(paused).await?)
            }
            CommandKind::UpdateAgent(version) => {
                self.request_update(&version)?;
                ReplyResult::Ok
            }
            CommandKind::RunBackup { run, definition } => {
                ops.run_backup(self.definition(definition).await?, run)
                    .await?;
                ReplyResult::Ok
            }
            CommandKind::RestoreBackup {
                restore,
                definition,
            } => {
                ops.restore_backup(self.definition(definition).await?, restore)
                    .await?;
                ReplyResult::Ok
            }
            CommandKind::DeleteBackup(delete) => {
                ops.delete_backup(delete).await?;
                ReplyResult::Ok
            }
        })
    }

    /// Upserts a command's definition into the desired state and reads it back
    /// with its secrets sealed by the node key.
    async fn definition(&self, plain: PlainDefinition) -> Result<ServiceDefinition, AgentError> {
        // The revision of a definition is its service's `updated_at`.
        let revision = plain.service.updated_at.as_millis();
        let desired = plain.into_desired(revision);
        desired.validate()?;
        let id = desired.id();
        self.ports
            .desired
            .apply(&DesiredSnapshot {
                services: vec![desired],
                complete: false,
            })
            .await?;
        self.workloads.definition(id).await?.ok_or_else(|| {
            AgentError::Repository(RepositoryError::NotFound {
                entity: "desired service",
                id: id.to_string(),
            })
        })
    }

    /// Records the deployment and its release on this node, then runs it. A
    /// deployment this node already finished is answered as it is. The
    /// registry credential is handed to the deployer in memory only.
    async fn deploy(
        &self,
        deployment: Deployment,
        release: Release,
        definition: PlainDefinition,
        registry_auth: Option<RegistryAuth>,
    ) -> Result<Deployment, AgentError> {
        let definition = self.definition(definition).await?;
        if let Some(known) = self.ports.deployments.get(deployment.id).await? {
            if known.status.is_terminal() {
                return Ok(known);
            }
            return Err(already_running(&known));
        }
        if deployment.status != DeploymentStatus::Queued {
            return Err(AgentError::Invalid(ValidationError::new(
                "deploy request",
                deployment.id.to_string(),
                "the deployment must be queued",
            )));
        }
        if self.ports.releases.get(release.id).await?.is_none() {
            self.ports.releases.insert(&release).await?;
        }
        self.ports.deployments.insert(&deployment).await?;
        self.ops
            .deploy(DeployRequest {
                deployment,
                release,
                definition,
                registry_auth,
            })
            .await
    }

    /// Recovers a deployment of this node from its local record (the node's
    /// copy is authoritative). A finished deployment is answered as it is.
    async fn recover(
        &self,
        deployment: Deployment,
        definition: PlainDefinition,
    ) -> Result<Deployment, AgentError> {
        let definition = self.definition(definition).await?;
        let Some(known) = self.ports.deployments.get(deployment.id).await? else {
            return Err(AgentError::Invalid(ValidationError::new(
                "deployment",
                deployment.id.to_string(),
                "is not known on this node",
            )));
        };
        if known.status.is_terminal() {
            return Ok(known);
        }
        self.ops.recover(known, definition).await
    }

    /// Applies a `DesiredSnapshot` of the Control Plane to the desired state.
    ///
    /// A complete snapshot is authoritative for the services this node runs:
    /// every service of the stored desired state it does not list (moved to
    /// other nodes or deleted while this node was offline) has its containers
    /// and route removed, then leaves the desired state, exactly like a
    /// `Remove` command. Only services of the desired state are touched, and
    /// only through their Zefir labels, so containers Zefir does not manage
    /// are never removed. A service with an active deployment on this node is
    /// kept (a snapshot built before the deploy was queued must not stop it);
    /// a service whose removal fails is kept too, and the next complete
    /// snapshot tries again. An upsert (`complete: false`) removes nothing.
    ///
    /// Returns the services removed.
    ///
    /// # Errors
    ///
    /// The repositories' errors; the snapshot is then not applied.
    pub async fn apply_snapshot(
        &self,
        snapshot: &DesiredSnapshot,
    ) -> Result<Vec<ServiceId>, AgentError> {
        snapshot.validate()?;
        let stored = self.ports.desired.revisions().await?;
        let dropped = snapshot.removals(stored.into_iter().map(|(id, _)| id));
        let mut removed = Vec::with_capacity(dropped.len());
        if !dropped.is_empty() {
            let deploying: HashSet<ServiceId> = self
                .ports
                .deployments
                .list_active()
                .await?
                .into_iter()
                .map(|d| d.service_id)
                .collect();
            for id in dropped {
                if deploying.contains(&id) {
                    warn!(service = %id, "kept a service left out of the desired state: it is being deployed");
                    continue;
                }
                let Some(definition) = self.workloads.definition(id).await? else {
                    continue;
                };
                let name = definition.service.name.clone();
                match self.ops.remove(definition).await {
                    Ok(()) => {
                        self.ports.desired.remove(id).await?;
                        info!(service = %name, "removed a service this node no longer runs");
                        removed.push(id);
                    }
                    Err(err) => {
                        warn!(service = %name, error = %err, "could not remove a service this node no longer runs; retried at the next snapshot");
                    }
                }
            }
        }
        // The removals are done; services kept above stay in the desired state.
        self.ports
            .desired
            .apply(&DesiredSnapshot {
                services: snapshot.services.clone(),
                complete: false,
            })
            .await?;
        Ok(removed)
    }

    /// Removes the service's containers and route, then drops it from the
    /// desired state. Secrets are not needed to remove containers.
    async fn remove(&self, plain: PlainDefinition) -> Result<(), AgentError> {
        let id = plain.service.id;
        let mut definition = ServiceDefinition::new(plain.project, plain.service);
        definition.domains = plain.domains;
        self.ops.remove(definition).await?;
        self.ports.desired.remove(id).await?;
        Ok(())
    }
}

fn already_running(deployment: &Deployment) -> AgentError {
    AgentError::Invalid(ValidationError::new(
        "deployment",
        deployment.id.to_string(),
        format!("is already {} on this node", deployment.status),
    ))
}

fn error_reply(request_id: RequestId, error: AgentError) -> proto::Reply {
    Reply {
        request_id,
        result: ReplyResult::Error(error),
    }
    .into_proto()
}
