//! Self-update: release checks, the operator's settings, the automatic
//! scheduler and the request handed to this host's privileged updater (see
//! `docs/updates.md`).
//!
//! The Control Plane never installs anything itself: it writes the version
//! it wants into the request file watched by `zefir-updater.path`, and reads
//! the outcome back from the updater's status file, at startup and every
//! minute ([`ControlPlane::update_tick`]).

use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use zefir_adapters::update::decode_run;
use zefir_domain::ports::{FeedError, ReleaseFeed, UpdateRepository};
use zefir_domain::update::{
    Availability, Decision, MaintenanceWindow, PendingRequest, REQUEST_EXPIRY, SchedulerInput,
    UpdateMode, UpdatePhase, UpdateRun, UpdateSettings, UpdateState, Version, availability, decide,
    render_request,
};
use zefir_domain::{Actor, ActorKind, Timestamp};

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
}

/// The self-update of a Control Plane: its ports and a lock serializing
/// changes to its state.
pub(super) struct Updates {
    ports: UpdatePorts,
    lock: tokio::sync::Mutex<()>,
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
}

/// The system as an audit actor.
fn system() -> Actor {
    Actor {
        kind: ActorKind::System,
        id: None,
        name: Some("self-update".to_owned()),
    }
}

/// Writes `version` to the request file atomically (a temporary file in the
/// same directory, renamed), so the path unit never sees half a request.
fn write_request(path: &Path, version: &Version) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let temp = dir.join(".request.tmp");
    let _ = std::fs::remove_file(&temp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o640)
        .open(&temp)?;
    file.write_all(render_request(version).as_bytes())?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, path)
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
    pub(super) fn new(ports: UpdatePorts) -> Self {
        Self {
            ports,
            lock: tokio::sync::Mutex::new(()),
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
        Ok(UpdateView {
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
    pub async fn apply_update(&self) -> Result<ApplyOutcome, AppError> {
        let updates = self.update_ports()?;
        let ports = &updates.ports;
        let _guard = updates.lock.lock().await;
        let mut state = ports.repository.state().await?;
        let version = match availability(&ports.current, state.latest.as_ref()) {
            Availability::Available(version) => version,
            Availability::UpToDate => {
                return Err(AppError::Conflict(format!(
                    "Zefir {} is up to date (check for updates first)",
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
    pub async fn update_tick(&self) -> Result<Option<UpdateRun>, AppError> {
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
    async fn schedule(&self, updates: &Updates) -> Result<(), AppError> {
        let ports = &updates.ports;
        let _guard = updates.lock.lock().await;
        let settings = ports.repository.settings().await?;
        let mut state = ports.repository.state().await?;
        let decision = decide(SchedulerInput {
            settings: &settings,
            current: &ports.current,
            state: &state,
            now: self.clock.now(),
            busy: self.busy().await?,
            updater_installed: ports.files.trigger.exists(),
        });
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
