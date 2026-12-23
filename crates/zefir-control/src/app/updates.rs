//! Self-update: release checks, the operator's settings, the automatic
//! scheduler and the request handed to this host's privileged updater (see
//! `docs/updates.md`).
//!
//! The Control Plane never installs anything itself: it writes the version
//! it wants into the request file watched by `zefir-updater.path`, and reads
//! the outcome back from the updater's status file, at startup and every
//! minute ([`ControlPlane::update_tick`]).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use zefir_adapters::update::{decode_run, write_request};
use zefir_domain::ports::{FeedError, ReleaseFeed, UpdateRepository};
use zefir_domain::update::{
    Availability, Decision, MaintenanceWindow, PendingRequest, REQUEST_EXPIRY, SchedulerInput,
    UpdateMode, UpdatePhase, UpdateRun, UpdateSettings, UpdateState, Version, availability, decide,
};
use zefir_domain::{Actor, ActorKind, NodeId, NodeName, Timestamp};

use crate::fleet::AgentSession;

use super::{AppError, AuditEvent, ControlPlane};

/// How often the scheduler looks at the state.
pub const UPDATE_TICK: Duration = Duration::from_mins(1);

/// The files shared with the privileged updater.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateFiles {
    /// The request file `zefir-updater.path` watches.
    pub request: PathBuf,
    /// The updater's status file.
    pub status: PathBuf,
    /// The updater's trigger unit: the updater is installed when it exists.
    pub trigger: PathBuf,
}

/// What the self-update needs.
pub struct UpdatePorts {
    /// Settings and state.
    pub repository: Arc<dyn UpdateRepository>,
    /// Where releases are learned about; `None` when checks are disabled
    /// (`[updates] check = false`).
    pub feed: Option<Arc<dyn ReleaseFeed>>,
    /// The files shared with the updater.
    pub files: UpdateFiles,
    /// The running version.
    pub current: Version,
    /// Time between two automatic checks.
    pub check_interval: Duration,
    /// How long a node may take to come back with the new version after
    /// `UpdateAgent` (10 minutes in production).
    pub agent_timeout: Duration,
    /// How often the rollout looks whether the node is back.
    pub agent_poll: Duration,
}

/// The self-update of a Control Plane: its ports and a lock serializing
/// changes to its state.
pub(super) struct Updates {
    ports: UpdatePorts,
    lock: tokio::sync::Mutex<()>,
    /// The agent rollout: the last one's results, and whether it runs.
    rollout: std::sync::Mutex<AgentRollout>,
    /// Since when the agents should follow this Control Plane's own update.
    agents_due: std::sync::Mutex<Option<Timestamp>>,
}

/// How long after its own update the Control Plane keeps trying to start the
/// agent rollout (the agents reconnect after its restart).
const AGENTS_DUE_FOR: Duration = Duration::from_mins(30);

/// The agent rollout (kept in memory: a restart starts a new one when agents
/// still lag).
#[derive(Debug, Default)]
struct AgentRollout {
    running: bool,
    results: std::collections::BTreeMap<String, AgentUpdate>,
}

/// Where one node's agent stands with the update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentUpdateState {
    /// It runs the Control Plane's version (or newer).
    UpToDate,
    /// It runs an older version and can update itself.
    Behind,
    /// It runs an older version without the updater units (re-run
    /// `install.sh` there).
    Unsupported,
    /// It has no session: skipped.
    Offline,
    /// `UpdateAgent` was sent; waiting for it to come back.
    Updating,
    /// It came back with the new version.
    Updated,
    /// It refused, or did not come back in time: the rollout stopped.
    Failed,
}

impl AgentUpdateState {
    /// The API name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::UpToDate => "up_to_date",
            Self::Behind => "behind",
            Self::Unsupported => "unsupported",
            Self::Offline => "offline",
            Self::Updating => "updating",
            Self::Updated => "updated",
            Self::Failed => "failed",
        }
    }
}

/// One node's agent and the update.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentUpdate {
    /// The node.
    pub node: String,
    /// The version its agent reported (`None` when offline).
    pub version: Option<String>,
    /// Where it stands.
    pub state: AgentUpdateState,
    /// Why it failed.
    pub error: Option<String>,
}

/// Everything the dashboard shows about updates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateView {
    /// The running version.
    pub current: Version,
    /// The operator's settings.
    pub settings: UpdateSettings,
    /// The remembered state (latest release, pending request…).
    pub state: UpdateState,
    /// How the latest release compares with the running version.
    pub availability: Availability,
    /// Whether releases are checked at all (`[updates] check`).
    pub check_enabled: bool,
    /// Whether this host runs the updater units.
    pub updater_installed: bool,
    /// The updater's last run on this host.
    pub last_run: Option<UpdateRun>,
    /// When the next automatic update may start (automatic mode with an
    /// update available).
    pub next_window_at: Option<Timestamp>,
    /// The agents of the remote nodes.
    pub agents: Vec<AgentUpdate>,
    /// Whether the agent rollout runs.
    pub agents_updating: bool,
}

/// `PUT /update/settings`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSettingsInput {
    /// `automatic`, `notify` or `off`.
    pub mode: String,
    /// The maintenance window (UTC).
    pub window: WindowInput,
}

/// A maintenance window as `HH:MM` strings.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowInput {
    /// Start, `HH:MM` UTC.
    pub start: String,
    /// End, `HH:MM` UTC.
    pub end: String,
}

/// What `POST /update/apply` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// This host's updater was asked for this version.
    Requested(Version),
    /// The Control Plane is up to date: the agents that lag are being
    /// updated to its version, one node at a time.
    Agents,
}

/// The system as an audit actor.
fn system() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: None,
        name: Some("self-update".to_owned()),
    }
}

/// The updater's last run, if its status file exists and is valid.
fn read_run(path: &Path) -> Option<UpdateRun> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return None,
        Err(err) => {
            warn!(path = %path.display(), error = %err, "cannot read the updater's status");
            return None;
        }
    };
    decode_run(&text)
        .inspect_err(
            |err| warn!(path = %path.display(), error = %err, "ignoring the updater's status"),
        )
        .ok()
}

impl Updates {
    fn rollout(&self) -> std::sync::MutexGuard<'_, AgentRollout> {
        self.rollout
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn agents_due(&self) -> std::sync::MutexGuard<'_, Option<Timestamp>> {
        self.agents_due
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn record_result(&self, result: &AgentUpdate) {
        self.rollout()
            .results
            .insert(result.node.clone(), result.clone());
    }

    pub(super) fn new(ports: UpdatePorts) -> Self {
        Self {
            ports,
            lock: tokio::sync::Mutex::new(()),
            rollout: std::sync::Mutex::new(AgentRollout::default()),
            agents_due: std::sync::Mutex::new(None),
        }
    }
}

impl ControlPlane {
    /// Enables the self-update (without it, the update endpoints answer
    /// `503`).
    #[must_use]
    pub fn with_updates(mut self, ports: UpdatePorts) -> Self {
        self.updates = Some(Updates::new(ports));
        self
    }

    fn update_ports(&self) -> Result<&Updates, AppError> {
        self.updates
            .as_ref()
            .ok_or_else(|| AppError::Unavailable("self-update is not enabled".to_owned()))
    }

    async fn busy(&self) -> Result<bool, AppError> {
        Ok(!self.repos.deployments.list_active().await?.is_empty())
    }

    /// The current update status.
    ///
    /// # Errors
    ///
    /// `Unavailable` without the self-update; storage failures.
    pub async fn update_status(&self) -> Result<UpdateView, AppError> {
        let updates = self.update_ports()?;
        let ports = &updates.ports;
        let settings = ports.repository.settings().await?;
        let state = ports.repository.state().await?;
        let availability = availability(&ports.current, state.latest.as_ref());
        let automatic = settings.mode == UpdateMode::Automatic
            && matches!(&availability, Availability::Available(v) if state.skipped.as_ref() != Some(v));
        let agents = self.agent_updates(updates).await?;
        let agents_updating = updates.rollout().running;
        Ok(UpdateView {
            agents,
            agents_updating,
            next_window_at: automatic.then(|| settings.window.next_opening(self.clock.now())),
            current: ports.current.clone(),
            check_enabled: ports.feed.is_some(),
            updater_installed: ports.files.trigger.exists(),
            last_run: read_run(&ports.files.status),
            settings,
            state,
            availability,
        })
    }

    /// Asks the release feed for the latest release now and remembers it.
    ///
    /// # Errors
    ///
    /// `Unavailable` without the self-update or with checks disabled;
    /// storage failures. A feed failure is not an error: it is stored and
    /// shown (`check_error`).
    pub async fn check_for_updates(&self) -> Result<UpdateView, AppError> {
        let updates = self.update_ports()?;
        let feed = updates.ports.feed.as_ref().ok_or_else(|| {
            AppError::Unavailable(
                "release checks are disabled ([updates] check = false)".to_owned(),
            )
        })?;
        let result = feed.latest().await;
        {
            let _guard = updates.lock.lock().await;
            let mut state = updates.ports.repository.state().await?;
            state.checked_at = Some(self.clock.now());
            match result {
                Ok(release) => {
                    info!(latest = %release.version, current = %updates.ports.current, "checked for updates");
                    state.latest = Some(release);
                    state.check_error = None;
                }
                Err(FeedError::NoRelease) => {
                    state.latest = None;
                    state.check_error = None;
                }
                Err(err) => {
                    warn!(error = %err, "cannot check for updates");
                    state.check_error = Some(err.to_string());
                }
            }
            updates.ports.repository.save_state(&state).await?;
        }
        self.update_status().await
    }

    /// Replaces the update settings.
    ///
    /// # Errors
    ///
    /// `Invalid` mode or window; `Unavailable` without the self-update.
    pub async fn set_update_settings(
        &self,
        input: UpdateSettingsInput,
    ) -> Result<UpdateSettings, AppError> {
        let updates = self.update_ports()?;
        let settings = UpdateSettings {
            mode: input.mode.parse()?,
            window: MaintenanceWindow::new(&input.window.start, &input.window.end)?,
        };
        updates.ports.repository.save_settings(&settings).await?;
        info!(mode = %settings.mode, window = %settings.window, "update settings changed");
        Ok(settings)
    }

    /// Applies the latest release now: asks this host's updater for it.
    ///
    /// # Errors
    ///
    /// `Unavailable` when the updater is not installed on this host;
    /// `Conflict` when up to date, on a major upgrade, a release without
    /// `SHA256SUMS`, a pending request or a running deployment.
    pub async fn apply_update(self: &Arc<Self>) -> Result<ApplyOutcome, AppError> {
        let updates = self.update_ports()?;
        let ports = &updates.ports;
        let _guard = updates.lock.lock().await;
        let mut state = ports.repository.state().await?;
        let version = match availability(&ports.current, state.latest.as_ref()) {
            Availability::Available(version) => version,
            Availability::UpToDate => {
                if self.start_agent_rollout(updates).await? {
                    return Ok(ApplyOutcome::Agents);
                }
                return Err(AppError::Conflict(format!(
                    "Zefir {} is up to date, and so are the agents that can update themselves \
                     (check for updates first)",
                    ports.current
                )));
            }
            Availability::MajorUpgrade(version) => {
                return Err(AppError::Conflict(format!(
                    "{version} is a new major version: follow its release notes and run \
                     install.sh on every node (see docs/updates.md)"
                )));
            }
            Availability::NotInstallable(version) => {
                return Err(AppError::Conflict(format!(
                    "the {version} release has no SHA256SUMS: it cannot be verified"
                )));
            }
        };
        if !ports.files.trigger.exists() {
            return Err(AppError::Unavailable(
                "the updater is not installed on this host: run install.sh (or zefir install) \
                 once more (see docs/installation.md#upgrading-from-010)"
                    .to_owned(),
            ));
        }
        if let Some(pending) = &state.request {
            return Err(AppError::Conflict(format!(
                "an update to {} is already in progress",
                pending.version
            )));
        }
        if self.busy().await? {
            return Err(AppError::Conflict(
                "a deployment is running: apply the update once it is over".to_owned(),
            ));
        }
        self.request_update(ports, &mut state, &version)?;
        ports.repository.save_state(&state).await?;
        Ok(ApplyOutcome::Requested(version))
    }

    /// Writes the request file and remembers the request in `state`.
    fn request_update(
        &self,
        ports: &UpdatePorts,
        state: &mut UpdateState,
        version: &Version,
    ) -> Result<(), AppError> {
        write_request(&ports.files.request, version).map_err(|err| {
            AppError::Unavailable(format!(
                "cannot write the update request {}: {err}",
                ports.files.request.display()
            ))
        })?;
        info!(version = %version, "update requested from the updater");
        state.request = Some(PendingRequest {
            version: version.clone(),
            requested_at: self.clock.now(),
        });
        Ok(())
    }

    /// Records a finished updater run not seen before (audit log), clears the
    /// request it answered and, when it did not succeed, skips its version in
    /// automatic mode. Returns that run.
    async fn reconcile_run(&self, updates: &Updates) -> Result<Option<UpdateRun>, AppError> {
        let ports = &updates.ports;
        let Some(run) = read_run(&ports.files.status) else {
            return Ok(None);
        };
        if !run.phase.is_terminal() {
            return Ok(None);
        }
        let mut state = ports.repository.state().await?;
        if state.seen_run.as_deref() == Some(run.id.as_str()) {
            return Ok(None);
        }
        if state.request.as_ref().is_some_and(|r| {
            run.started_at >= r.requested_at || Some(&r.version) == run.to.as_ref()
        }) {
            state.request = None;
        }
        if matches!(run.phase, UpdatePhase::RolledBack | UpdatePhase::Failed)
            && let Some(to) = &run.to
        {
            state.skipped = Some(to.clone());
        }
        state.seen_run = Some(run.id.clone());
        ports.repository.save_state(&state).await?;
        info!(run = %run.id, phase = %run.phase, from = %run.from, "update run finished");
        self.record(AuditEvent {
            actor: system(),
            action: format!("update.{}", run.phase),
            target: "/api/v1/update".to_owned(),
            ip: None,
            status: None,
            details: json!({
                "run": run.id,
                "from": run.from.to_string(),
                "to": run.to.as_ref().map(ToString::to_string),
                "error": run.error,
            }),
        })
        .await;
        Ok(Some(run))
    }

    /// One pass of the scheduler: reports a finished updater run, forgets a
    /// request the updater never picked up, checks for a release when due,
    /// and requests an update in automatic mode when [`decide`] says so.
    /// Returns the run it reported, if any.
    ///
    /// # Errors
    ///
    /// `Unavailable` without the self-update; storage failures.
    pub async fn update_tick(self: &Arc<Self>) -> Result<Option<UpdateRun>, AppError> {
        let updates = self.update_ports()?;
        let ports = &updates.ports;
        let reported = {
            let _guard = updates.lock.lock().await;
            let reported = self.reconcile_run(updates).await?;
            self.expire_request(ports).await?;
            reported
        };
        let state = ports.repository.state().await?;
        let settings = ports.repository.settings().await?;
        let now = self.clock.now();
        let due = state
            .checked_at
            .is_none_or(|at| now.duration_since(at) >= ports.check_interval);
        if ports.feed.is_some() && settings.mode != UpdateMode::Off && due {
            self.check_for_updates().await?;
        }
        // This Control Plane runs the version it updated to: the agents
        // follow. They reconnect after its restart, so the rollout is tried at
        // every tick for a while rather than once.
        if let Some(run) = &reported
            && run.phase == UpdatePhase::Succeeded
            && run.to.as_ref() == Some(&ports.current)
        {
            *updates.agents_due() = Some(now);
        }
        let due_since = *updates.agents_due();
        if let Some(since) = due_since {
            let expired = now.duration_since(since) > AGENTS_DUE_FOR;
            if expired || self.start_agent_rollout(updates).await? {
                *updates.agents_due() = None;
            }
        }
        self.schedule(updates).await?;
        Ok(reported)
    }

    /// Forgets a request older than [`REQUEST_EXPIRY`] the updater never
    /// picked up (its units are missing or stopped), and removes its file.
    async fn expire_request(&self, ports: &UpdatePorts) -> Result<(), AppError> {
        let mut state = ports.repository.state().await?;
        let Some(request) = &state.request else {
            return Ok(());
        };
        if self.clock.now().duration_since(request.requested_at) < REQUEST_EXPIRY {
            return Ok(());
        }
        let started = read_run(&ports.files.status)
            .is_some_and(|run| run.started_at >= request.requested_at && !run.phase.is_terminal());
        if started {
            return Ok(());
        }
        warn!(version = %request.version, "the updater never picked the update request up: forgetting it");
        let _ = std::fs::remove_file(&ports.files.request);
        state.request = None;
        ports.repository.save_state(&state).await?;
        Ok(())
    }

    /// Requests the update automatically when the scheduler decides so.
    async fn schedule(self: &Arc<Self>, updates: &Updates) -> Result<(), AppError> {
        let ports = &updates.ports;
        let _guard = updates.lock.lock().await;
        let settings = ports.repository.settings().await?;
        let mut state = ports.repository.state().await?;
        let now = self.clock.now();
        let busy = self.busy().await?;
        let decision = decide(SchedulerInput {
            settings: &settings,
            current: &ports.current,
            state: &state,
            now,
            busy,
            updater_installed: ports.files.trigger.exists(),
        });
        // Agents that lag (offline during the last rollout, or installed
        // later) catch up inside the window too.
        if decision == Decision::Idle
            && settings.mode == UpdateMode::Automatic
            && settings.window.contains(now)
            && !busy
            && state.request.is_none()
        {
            self.start_agent_rollout(updates).await?;
        }
        let Decision::Apply(version) = decision else {
            return Ok(());
        };
        self.request_update(ports, &mut state, &version)?;
        ports.repository.save_state(&state).await?;
        self.record(AuditEvent {
            actor: system(),
            action: "update.request".to_owned(),
            target: "/api/v1/update".to_owned(),
            ip: None,
            status: None,
            details: json!({ "version": version.to_string(), "automatic": true }),
        })
        .await;
        Ok(())
    }

    /// The remote nodes that are not revoked, by name.
    async fn remote_nodes(&self) -> Result<Vec<(NodeId, NodeName)>, AppError> {
        let mut nodes: Vec<(NodeId, NodeName)> = self
            .repos
            .nodes
            .list()
            .await?
            .into_iter()
            .filter(|record| !record.local && !record.status.is_revoked())
            .map(|record| (record.node.id, record.node.name))
            .collect();
        nodes.sort_by(|a, b| a.1.as_str().cmp(b.1.as_str()));
        Ok(nodes)
    }

    /// What the agent of `node` said when its session opened, if it holds one.
    fn agent_session(&self, node: NodeId) -> Option<AgentSession> {
        self.remote.get().and_then(|server| server.session(node))
    }

    /// Where `session` stands against `target`.
    fn agent_state(session: Option<&AgentSession>, target: &Version) -> AgentUpdateState {
        match session {
            None => AgentUpdateState::Offline,
            Some(session) if Version::parse(&session.version).is_ok_and(|v| v >= *target) => {
                AgentUpdateState::UpToDate
            }
            Some(session) if session.can_self_update() => AgentUpdateState::Behind,
            Some(_) => AgentUpdateState::Unsupported,
        }
    }

    /// The agents of the remote nodes: the last rollout's result for a node
    /// while it still says the same, its current state otherwise.
    async fn agent_updates(&self, updates: &Updates) -> Result<Vec<AgentUpdate>, AppError> {
        let target = &updates.ports.current;
        let results = updates.rollout().results.clone();
        Ok(self
            .remote_nodes()
            .await?
            .into_iter()
            .map(|(id, name)| {
                let session = self.agent_session(id);
                let now = AgentUpdate {
                    node: name.to_string(),
                    version: session.as_ref().map(|s| s.version.clone()),
                    state: Self::agent_state(session.as_ref(), target),
                    error: None,
                };
                match results.get(name.as_str()) {
                    // A failure or an update in progress stays visible until the
                    // node catches up.
                    Some(result)
                        if now.state != AgentUpdateState::UpToDate
                            && matches!(
                                result.state,
                                AgentUpdateState::Failed | AgentUpdateState::Updating
                            ) =>
                    {
                        AgentUpdate {
                            version: now.version,
                            ..result.clone()
                        }
                    }
                    Some(result)
                        if now.state == AgentUpdateState::UpToDate
                            && result.state == AgentUpdateState::Updated =>
                    {
                        AgentUpdate {
                            version: now.version,
                            ..result.clone()
                        }
                    }
                    _ => now,
                }
            })
            .collect())
    }

    /// Starts updating the agents that lag behind this Control Plane, one
    /// node at a time, unless a rollout runs or none lags. Returns whether
    /// one started.
    async fn start_agent_rollout(self: &Arc<Self>, updates: &Updates) -> Result<bool, AppError> {
        let target = updates.ports.current.clone();
        let lagging = self.remote_nodes().await?.into_iter().any(|(id, _)| {
            Self::agent_state(self.agent_session(id).as_ref(), &target) == AgentUpdateState::Behind
        });
        {
            let mut rollout = updates.rollout();
            if rollout.running || !lagging {
                return Ok(false);
            }
            rollout.running = true;
            rollout.results.clear();
        }
        info!(version = %target, "updating the agents, one node at a time");
        let app = Arc::clone(self);
        self.spawn(async move {
            let shutdown = app.shutdown.clone();
            tokio::select! {
                () = shutdown.cancelled() => {}
                () = app.agent_rollout(target) => {}
            }
            if let Some(updates) = &app.updates {
                updates.rollout().running = false;
            }
        });
        Ok(true)
    }

    /// Updates the agents to `target`, one node at a time by name: offline
    /// nodes and agents without the updater are skipped and reported; the
    /// rollout stops at the first node that refuses or does not come back
    /// with `target` in time (its updater rolls it back).
    async fn agent_rollout(&self, target: Version) {
        let Some(updates) = &self.updates else {
            return;
        };
        let nodes = match self.remote_nodes().await {
            Ok(nodes) => nodes,
            Err(err) => {
                warn!(error = %err, "cannot list the nodes to update");
                return;
            }
        };
        let mut summary = Vec::new();
        for (id, name) in nodes {
            let session = self.agent_session(id);
            let state = Self::agent_state(session.as_ref(), &target);
            let mut result = AgentUpdate {
                node: name.to_string(),
                version: session.map(|s| s.version),
                state,
                error: None,
            };
            if state == AgentUpdateState::Behind {
                result.state = AgentUpdateState::Updating;
                updates.record_result(&result);
                result = self.update_one(updates, id, &name, &target, result).await;
            }
            updates.record_result(&result);
            summary.push(json!({
                "node": result.node,
                "state": result.state.as_str(),
                "error": result.error,
            }));
            if result.state == AgentUpdateState::Failed {
                warn!(node = %name, error = ?result.error, "agent update failed: the rollout stops");
                break;
            }
        }
        self.record(AuditEvent {
            actor: system(),
            action: "update.agents".to_owned(),
            target: "/api/v1/update".to_owned(),
            ip: None,
            status: None,
            details: json!({ "version": target.to_string(), "nodes": summary }),
        })
        .await;
    }

    /// Sends `UpdateAgent` to one node and waits for it to come back with
    /// `target`.
    async fn update_one(
        &self,
        updates: &Updates,
        id: NodeId,
        name: &NodeName,
        target: &Version,
        mut result: AgentUpdate,
    ) -> AgentUpdate {
        let Some(server) = self.remote.get() else {
            result.state = AgentUpdateState::Offline;
            return result;
        };
        info!(node = %name, version = %target, "asking the agent to update");
        if let Err(err) = server.agent(id, name.clone()).update_agent(target).await {
            result.state = AgentUpdateState::Failed;
            result.error = Some(err.to_string());
            return result;
        }
        let deadline = tokio::time::Instant::now() + updates.ports.agent_timeout;
        loop {
            if let Some(session) = self.agent_session(id)
                && Version::parse(&session.version).is_ok_and(|v| v >= *target)
            {
                info!(node = %name, version = %session.version, "agent updated");
                result.state = AgentUpdateState::Updated;
                result.version = Some(session.version);
                return result;
            }
            if tokio::time::Instant::now() >= deadline {
                result.state = AgentUpdateState::Failed;
                result.error = Some(format!(
                    "did not come back with {target} within {} s (its updater rolls back a failed \
                     update; see journalctl -u zefir-updater on the node)",
                    updates.ports.agent_timeout.as_secs()
                ));
                return result;
            }
            tokio::time::sleep(updates.ports.agent_poll).await;
        }
    }

    /// Runs [`Self::update_tick`] now and every [`UPDATE_TICK`] until
    /// `shutdown`.
    pub async fn run_updates(self: Arc<Self>, shutdown: CancellationToken) {
        let mut interval = tokio::time::interval(UPDATE_TICK);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = interval.tick() => {
                    if let Err(err) = self.update_tick().await {
                        warn!(error = %err, "self-update tick failed");
                    }
                }
            }
        }
    }
}
