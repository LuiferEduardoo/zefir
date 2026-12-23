//! [`Executor`]: the [`MigrationExecutor`] of `zefir install`.
//!
//! 1. **Backup** (before any change) under `<data_dir>/migration/<UTC
//!    timestamp>/`: `nginx -T`, the original of every nginx file holding a
//!    site, `docker inspect` of every selected container, and the
//!    [`Manifest`], rewritten after every step.
//! 2. **Hand-over** of ports 80/443 ([`HandOver`]): nginx is rebound to
//!    where Caddy forwards (every site keeps serving through Caddy's
//!    fallback route; HTTPS redirects are disabled), or, for an nginx
//!    container publishing 80/443, stopped. Then Caddy starts. On a host an
//!    earlier migration already handed over (nginx serves its kept sites on
//!    the hand-over address, behind Caddy's fallback route), nothing moves:
//!    the same address is kept and the fallback route keeps every domain
//!    nginx serves.
//! 3. **Each service**: project, service (without domains), secrets; stop the
//!    old container first for a stop-first candidate; deploy; route the
//!    domains to it; stop the old container (blue-green); disable its nginx
//!    sites; verify (the service runs, Caddy proxies each domain). Any
//!    failure restores that service: the Zefir service is deleted (never its
//!    volumes), the old container starts again, its nginx sites come back.
//! 4. **End**: when nginx serves no domain any more (counting the sites an
//!    earlier migration rebound), Caddy's fallback route is removed and nginx
//!    is stopped and disabled. Otherwise the route keeps the domains nginx
//!    still serves.
//!
//! The old containers are only stopped (restart policy `no`, so a reboot
//! does not start them next to their Zefir service); `zefir migrate
//! finalize` removes them, `zefir migrate rollback` undoes everything.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use zefir_domain::RegistryHost;
use zefir_domain::migration::{Candidate, Cutover, MigrationSelection, NginxHost};
use zefir_domain::ports::{
    Clock, MigrationError, MigrationEvent, MigrationExecutor, MigrationOutcome, MigrationProgress,
};

use super::manifest::{
    FileRecord, HandOver, Manifest, NGINX_DUMP, NginxRecord, ServiceRecord, ServiceState,
    backup_name, stamp,
};
use super::ports::{
    Backups, Containers, ControlPlane, Edge, ImportSpec, NginxControl, NginxLocator, StepError,
};
use super::registries::DockerLogins;
use super::rollback;
use super::sites::NginxPlan;

/// Everything the executor works through.
#[derive(Clone)]
pub struct Ports {
    /// Docker.
    pub containers: Arc<dyn Containers>,
    /// nginx, wherever it runs.
    pub nginx: Arc<dyn NginxLocator>,
    /// Caddy.
    pub edge: Arc<dyn Edge>,
    /// The Control Plane.
    pub api: Arc<dyn ControlPlane>,
    /// The backup directories.
    pub backups: Arc<dyn Backups>,
    /// The time, for the backup's name.
    pub clock: Arc<dyn Clock>,
    /// The host's `docker login` credentials, imported for the registries
    /// of the selected images.
    pub logins: Arc<dyn DockerLogins>,
}

/// Migrates a confirmed selection; see the module documentation.
#[derive(Clone)]
pub struct Executor {
    ports: Ports,
}

impl Executor {
    /// An executor working through `ports`.
    #[must_use]
    pub fn new(ports: Ports) -> Self {
        Self { ports }
    }
}

/// Reports one line.
pub(crate) fn report(progress: &dyn MigrationProgress, service: Option<&str>, message: String) {
    progress.report(MigrationEvent {
        service: service.map(str::to_owned),
        message,
    });
}

/// The service a candidate becomes.
#[must_use]
pub fn import_spec(candidate: &Candidate) -> ImportSpec {
    let (secrets, env): (Vec<_>, Vec<_>) = candidate.env.iter().partition(|e| e.secret);
    ImportSpec {
        project: candidate.project.clone(),
        service: candidate.service.clone(),
        image: candidate
            .image
            .as_ref()
            .map(ToString::to_string)
            .unwrap_or_default(),
        exposure: candidate.exposure,
        env: env
            .into_iter()
            .map(|e| (e.key.clone(), e.value.clone()))
            .collect(),
        secrets: secrets
            .into_iter()
            .map(|e| (e.key.clone(), e.value.clone()))
            .collect(),
        volumes: candidate.volumes.clone(),
        stop_first: matches!(candidate.cutover, Cutover::StopFirst { .. }),
        domains: candidate.domains.clone(),
    }
}

fn unavailable(message: impl std::fmt::Display) -> MigrationError {
    MigrationError::Unavailable(message.to_string())
}

#[async_trait]
impl MigrationExecutor for Executor {
    async fn preflight(&self, selection: &MigrationSelection) -> Result<(), MigrationError> {
        if selection.is_empty() {
            return Ok(());
        }
        self.ports.backups.check().map_err(unavailable)?;
        self.ports.api.check().await.map_err(unavailable)?;
        for candidate in selection.candidates() {
            if candidate.image.is_none() {
                return Err(unavailable(format!(
                    "`{}` has no image reference",
                    candidate.container_name
                )));
            }
        }
        let Some(host) = selection.nginx() else {
            return Ok(());
        };
        let nginx = self.ports.nginx.locate(host);
        nginx.test().await.map_err(|e| {
            unavailable(format!(
                "nginx's configuration does not pass `nginx -t`: {e}"
            ))
        })?;
        let plan = NginxPlan::new(selection).map_err(unavailable)?;
        if nginx.publishes_web_ports().await.map_err(unavailable)? {
            let kept = plan.kept_sites(selection.selected());
            if !kept.is_empty() {
                return Err(unavailable(format!(
                    "nginx runs in {host}, which publishes ports 80/443: Docker cannot unpublish them, so it stops and every site it serves must be migrated; not selected: {}",
                    kept.join(", ")
                )));
            }
            return Ok(());
        }
        let mut originals = BTreeMap::new();
        for file in plan.files() {
            originals.insert(file.clone(), nginx.read(file).await.map_err(unavailable)?);
        }
        for done in [&[][..], selection.selected()] {
            plan.render("127.0.0.1:8080", &originals, done)
                .map_err(|e| unavailable(format!("cannot rewrite nginx: {e}")))?;
        }
        Ok(())
    }

    async fn migrate(
        &self,
        selection: &MigrationSelection,
        progress: &dyn MigrationProgress,
    ) -> Result<MigrationOutcome, MigrationError> {
        if selection.is_empty() {
            return Ok(MigrationOutcome::default());
        }
        self.preflight(selection).await?;
        let mut run = Run::backup(&self.ports, selection, progress).await?;
        run.hand_over().await?;
        run.connect().await?;
        run.import_registry_credentials().await;
        for &index in selection.selected() {
            run.service(index).await?;
        }
        run.finish().await
    }
}

/// One migration in progress.
struct Run<'a> {
    ports: &'a Ports,
    selection: &'a MigrationSelection,
    progress: &'a dyn MigrationProgress,
    dir: PathBuf,
    manifest: Manifest,
    nginx: Option<Box<dyn NginxControl>>,
    plan: Option<NginxPlan>,
    originals: BTreeMap<String, String>,
    current: BTreeMap<String, String>,
    done: Vec<usize>,
    outcome: MigrationOutcome,
}

impl<'a> Run<'a> {
    fn say(&self, service: Option<&str>, message: impl Into<String>) {
        report(self.progress, service, message.into());
    }

    fn save(&self) -> Result<(), MigrationError> {
        self.manifest
            .save(self.ports.backups.as_ref(), &self.dir)
            .map_err(|e| MigrationError::Failed(format!("cannot record the migration: {e}")))
    }

    /// Writes the backup; nothing on the host changes yet.
    async fn backup(
        ports: &'a Ports,
        selection: &'a MigrationSelection,
        progress: &'a dyn MigrationProgress,
    ) -> Result<Self, MigrationError> {
        let started_at = stamp(ports.clock.now().as_millis());
        let dir = ports.backups.create(&started_at).map_err(unavailable)?;
        let mut run = Self {
            ports,
            selection,
            progress,
            dir: dir.clone(),
            manifest: Manifest {
                version: 1,
                started_at,
                nginx: None,
                edge_started: false,
                services: selection
                    .candidates()
                    .map(|c| ServiceRecord {
                        container: c.container_name.clone(),
                        project: c.project.to_string(),
                        service: c.service.to_string(),
                        state: ServiceState::Pending,
                        created: false,
                        stopped: false,
                        restart_policy: None,
                        error: None,
                    })
                    .collect(),
                rolled_back: false,
            },
            nginx: None,
            plan: None,
            originals: BTreeMap::new(),
            current: BTreeMap::new(),
            done: Vec::new(),
            outcome: MigrationOutcome {
                backup: Some(dir.display().to_string()),
                ..MigrationOutcome::default()
            },
        };
        run.say(None, format!("backing up to {}", dir.display()));
        for candidate in selection.candidates() {
            let state = ports
                .containers
                .inspect(&candidate.container_name)
                .await
                .map_err(unavailable)?
                .ok_or_else(|| {
                    unavailable(format!("container `{}` is gone", candidate.container_name))
                })?;
            ports
                .backups
                .write(
                    &dir,
                    &format!("containers/{}.json", candidate.container_name),
                    state.inspect.as_bytes(),
                )
                .map_err(unavailable)?;
        }
        if let Some(host) = selection.nginx() {
            run.backup_nginx(host).await?;
        }
        run.save().map_err(|e| unavailable(e.to_string()))?;
        Ok(run)
    }

    /// Backs nginx up: `nginx -T` and the original of every file holding a
    /// site (when it is rebound), and decides how it hands 80/443 over.
    async fn backup_nginx(&mut self, host: &NginxHost) -> Result<(), MigrationError> {
        let ports = self.ports;
        let dir = self.dir.clone();
        {
            let nginx = ports.nginx.locate(host);
            let dump = nginx.dump().await.map_err(unavailable)?;
            ports
                .backups
                .write(&dir, NGINX_DUMP, dump.as_bytes())
                .map_err(unavailable)?;
            let plan = NginxPlan::new(self.selection).map_err(unavailable)?;
            let hand_over = if nginx.publishes_web_ports().await.map_err(unavailable)? {
                HandOver::Stop
            } else {
                HandOver::Rebind
            };
            let mut files = Vec::new();
            if hand_over == HandOver::Rebind {
                for file in plan.files() {
                    let text = nginx.read(file).await.map_err(unavailable)?;
                    let backup = backup_name(file);
                    ports
                        .backups
                        .write(&dir, &backup, text.as_bytes())
                        .map_err(unavailable)?;
                    files.push(FileRecord {
                        path: file.clone(),
                        backup,
                    });
                    self.current.insert(file.clone(), text.clone());
                    self.originals.insert(file.clone(), text);
                }
            }
            self.manifest.nginx = Some(NginxRecord {
                location: host.into(),
                hand_over,
                files,
                listen: None,
                dial: None,
                joined: false,
                prepared: false,
                rewritten: false,
                stopped: false,
                fallback: false,
                restore: None,
                handed_over_before: false,
                previous_fallback: Vec::new(),
            });
            self.nginx = Some(nginx);
            self.plan = Some(plan);
        }
        Ok(())
    }

    fn hand_over_kind(&self) -> Option<HandOver> {
        self.manifest.nginx.as_ref().map(|n| n.hand_over)
    }

    fn nginx_record(&mut self) -> Option<&mut NginxRecord> {
        self.manifest.nginx.as_mut()
    }

    /// Rewrites nginx's files for the services done so far, then checks and
    /// reloads it when something changed.
    async fn apply_nginx(&mut self) -> Result<(), StepError> {
        let (Some(nginx), Some(plan)) = (&self.nginx, &self.plan) else {
            return Ok(());
        };
        let Some(listen) = self.manifest.nginx.as_ref().and_then(|n| n.listen.clone()) else {
            return Ok(());
        };
        let rendered = plan
            .render(&listen, &self.originals, &self.done)
            .map_err(StepError::new)?;
        let mut changed = false;
        for (path, text) in rendered {
            if self.current.get(&path) != Some(&text) {
                nginx.write(&path, &text).await?;
                self.current.insert(path, text);
                changed = true;
                if let Some(record) = self.manifest.nginx.as_mut() {
                    record.rewritten = true;
                }
            }
        }
        if changed {
            nginx.test().await?;
            nginx.reload().await?;
        }
        Ok(())
    }

    /// Points Caddy's fallback route at the domains nginx still serves.
    async fn update_fallback(&mut self) -> Result<(), StepError> {
        let Some(plan) = &self.plan else {
            return Ok(());
        };
        let Some(dial) = self.manifest.nginx.as_ref().and_then(|n| n.dial.clone()) else {
            return Ok(());
        };
        let hosts = plan.kept_hosts(&self.done);
        self.ports.edge.set_fallback(&hosts, &dial).await?;
        if let Some(record) = self.nginx_record() {
            record.fallback = !hosts.is_empty();
        }
        Ok(())
    }

    /// Fails the whole migration after undoing everything.
    async fn abort(&mut self, why: String) -> MigrationError {
        self.say(None, format!("{why}: rolling everything back"));
        let problems =
            rollback::undo(self.ports, &self.dir, &mut self.manifest, self.progress).await;
        if problems.is_empty() {
            MigrationError::Failed(format!("{why}; everything was restored"))
        } else {
            MigrationError::Failed(format!(
                "{why}; restoring failed too ({}): run `zefir migrate rollback --backup {}`",
                problems.join("; "),
                self.dir.display()
            ))
        }
    }

    /// Moves ports 80/443 from nginx to Caddy.
    async fn hand_over(&mut self) -> Result<(), MigrationError> {
        match self.hand_over_kind() {
            None => {
                let started = self.ports.edge.start().await.map_err(|e| {
                    MigrationError::Failed(format!("cannot start Caddy: {e}; nothing was changed"))
                })?;
                self.manifest.edge_started = started;
                self.save()
            }
            Some(HandOver::Stop) => self.hand_over_by_stopping().await,
            Some(HandOver::Rebind) => self.hand_over_by_rebinding().await,
        }
    }

    async fn hand_over_by_stopping(&mut self) -> Result<(), MigrationError> {
        self.say(
            None,
            "stopping nginx: its container publishes ports 80/443 (the sites are down until each service is migrated)",
        );
        let stopped = match &self.nginx {
            Some(nginx) => nginx.stop().await,
            None => Ok(None),
        };
        match stopped {
            Ok(restore) => {
                if let Some(record) = self.nginx_record() {
                    record.stopped = true;
                    record.restore = restore;
                }
                self.save()?;
            }
            Err(e) => {
                return Err(MigrationError::Failed(format!(
                    "cannot stop nginx: {e}; nothing was changed"
                )));
            }
        }
        match self.ports.edge.start().await {
            Ok(started) => {
                self.manifest.edge_started = started;
                self.say(None, "Caddy serves ports 80/443");
                self.save()
            }
            Err(e) => Err(self.abort(format!("cannot start Caddy: {e}")).await),
        }
    }

    async fn hand_over_by_rebinding(&mut self) -> Result<(), MigrationError> {
        // An earlier migration moved nginx behind Caddy: keep its address.
        let before = self
            .selection
            .handed_over_listen()
            .map(zefir_domain::migration::NginxListen::endpoint);
        let port = self
            .selection
            .handed_over_listen()
            .and_then(|l| l.port)
            .unwrap_or_else(|| self.selection.nginx_port().get());
        let previous = match (&before, &self.plan) {
            (Some(_), Some(plan)) => plan.kept_hosts(&[]),
            _ => Vec::new(),
        };
        let Some(nginx) = &self.nginx else {
            return Ok(());
        };
        // Idempotent when an earlier migration prepared it already.
        let rebind = nginx.prepare_rebind(port).await.map_err(|e| {
            MigrationError::Failed(format!("cannot prepare nginx: {e}; nothing was changed"))
        })?;
        if let Some(before) = before.as_deref().filter(|b| *b != rebind.listen) {
            if rebind.joined {
                // Best effort: the migration fails anyway, and says why.
                let _ = nginx.undo_rebind(&rebind).await;
            }
            return Err(MigrationError::Failed(format!(
                "an earlier migration moved nginx's sites to {before}, but Caddy now reaches nginx at {}: move them there by hand (or roll the earlier migration back) and retry; nothing was changed",
                rebind.listen
            )));
        }
        if let Some(record) = self.nginx_record() {
            // An earlier preparation is that migration's to undo.
            record.prepared = before.is_none();
            record.handed_over_before = before.is_some();
            record.previous_fallback = previous.iter().map(ToString::to_string).collect();
            record.listen = Some(rebind.listen.clone());
            record.dial = Some(rebind.dial.clone());
            record.joined = rebind.joined && before.is_none();
        }
        self.save()?;
        if let Some(before) = &before {
            self.say(
                None,
                format!(
                    "Caddy already holds ports 80/443: an earlier migration moved nginx's sites to {before} (Caddy forwards to {}); nothing to hand over",
                    rebind.dial
                ),
            );
        } else {
            self.say(
                None,
                format!(
                    "moving nginx's sites to {} (Caddy forwards to {})",
                    rebind.listen, rebind.dial
                ),
            );
        }
        if let Err(e) = self.apply_nginx().await {
            return Err(self.abort(format!("cannot rebind nginx: {e}")).await);
        }
        self.save()?;
        match self.ports.edge.start().await {
            Ok(started) => self.manifest.edge_started = started,
            Err(e) => return Err(self.abort(format!("cannot start Caddy: {e}")).await),
        }
        self.save()?;
        if let Err(e) = self.update_fallback().await {
            return Err(self
                .abort(format!("cannot route the kept sites to nginx: {e}"))
                .await);
        }
        if before.is_none() {
            self.say(
                None,
                "Caddy serves ports 80/443 and forwards the other domains to nginx",
            );
        }
        self.save()
    }

    /// Reaches the Control Plane (it starts once Caddy runs).
    async fn connect(&mut self) -> Result<(), MigrationError> {
        self.say(None, "waiting for the Control Plane");
        if let Err(e) = self.ports.api.connect().await {
            return Err(self
                .abort(format!("cannot reach the Control Plane: {e}"))
                .await);
        }
        Ok(())
    }

    /// Imports the host's `docker login` credential of each registry a
    /// selected image is pulled from, unless Zefir already has one for it
    /// (an operator's credential is never replaced). Best effort: a failure
    /// is reported and the services are migrated anyway (a private image
    /// then fails its deployment and is restored). Never shows a username
    /// or a password.
    async fn import_registry_credentials(&mut self) {
        let needed: BTreeSet<RegistryHost> = self
            .selection
            .candidates()
            .filter_map(|c| c.image.as_ref()?.registry_host())
            .collect();
        if needed.is_empty() {
            return;
        }
        let source = self.ports.logins.source();
        let logins = match self.ports.logins.load() {
            Ok(logins) => logins,
            Err(e) => {
                self.say(None, format!("registry credentials not imported: {e}"));
                return;
            }
        };
        let logins: Vec<_> = logins
            .into_iter()
            .filter(|l| needed.contains(&l.host))
            .collect();
        if logins.is_empty() {
            return;
        }
        let known = match self.ports.api.registry_hosts().await {
            Ok(hosts) => hosts,
            Err(e) => {
                self.say(None, format!("registry credentials not imported: {e}"));
                return;
            }
        };
        for login in logins {
            if known.contains(&login.host) {
                self.say(
                    None,
                    format!(
                        "registry {}: Zefir already has a credential; the one in {source} is not imported",
                        login.host
                    ),
                );
                continue;
            }
            match self.ports.api.add_registry(&login).await {
                Ok(()) => {
                    self.say(
                        None,
                        format!(
                            "registry {}: imported the `docker login` credential from {source}",
                            login.host
                        ),
                    );
                    self.outcome.registries.push(login.host.to_string());
                }
                Err(e) => self.say(None, format!("registry {}: not imported: {e}", login.host)),
            }
        }
    }

    fn candidate(&self, index: usize) -> &'a Candidate {
        &self.selection.plan().candidates[index]
    }

    fn record(&mut self, name: &str) -> Option<&mut ServiceRecord> {
        self.manifest.service_mut(name)
    }

    /// Migrates candidate `index`, restoring it on failure.
    async fn service(&mut self, index: usize) -> Result<(), MigrationError> {
        let candidate = self.candidate(index);
        let spec = import_spec(candidate);
        let name = spec.name();
        self.say(
            Some(&name),
            format!("migrating container `{}`", candidate.container_name),
        );
        match self.migrate_one(index, &spec).await {
            Ok(()) => {
                if let Some(record) = self.record(&name) {
                    record.state = ServiceState::Migrated;
                }
                self.say(Some(&name), "migrated");
                self.outcome.migrated.push(name);
                self.save()
            }
            Err(e) => {
                self.say(Some(&name), format!("failed: {e}; restoring it"));
                let problems = self.restore_one(index, &spec).await;
                let reason = if problems.is_empty() {
                    e.to_string()
                } else {
                    format!("{e} (restoring: {})", problems.join("; "))
                };
                if let Some(record) = self.record(&name) {
                    record.state = ServiceState::Restored;
                    record.error = Some(reason.clone());
                }
                self.outcome
                    .rolled_back
                    .push((name.clone(), reason.clone()));
                self.save()?;
                if self.hand_over_kind() == Some(HandOver::Stop) || !problems.is_empty() {
                    return Err(self.abort(format!("{name}: {reason}")).await);
                }
                self.say(Some(&name), "restored: the old container serves again");
                Ok(())
            }
        }
    }

    async fn stop_old(&mut self, name: &str, container: &str) -> Result<(), StepError> {
        let state = self
            .ports
            .containers
            .inspect(container)
            .await?
            .ok_or_else(|| StepError::new(format!("container `{container}` is gone")))?;
        if let Some(record) = self.record(name) {
            record.restart_policy = Some(state.restart_policy.clone());
        }
        // A reboot must not start it next to its Zefir service.
        self.ports
            .containers
            .set_restart_policy(container, "no")
            .await?;
        if let Some(record) = self.record(name) {
            record.stopped = true;
        }
        self.save().map_err(|e| StepError::new(e.to_string()))?;
        self.ports.containers.stop(container).await?;
        self.say(Some(name), format!("stopped container `{container}`"));
        Ok(())
    }

    async fn migrate_one(&mut self, index: usize, spec: &ImportSpec) -> Result<(), StepError> {
        let name = spec.name();
        let container = self.candidate(index).container_name.clone();
        let api = Arc::clone(&self.ports.api);
        api.ensure_project(&spec.project).await?;
        api.create_service(spec).await?;
        if let Some(record) = self.record(&name) {
            record.created = true;
        }
        self.save().map_err(|e| StepError::new(e.to_string()))?;
        self.say(
            Some(&name),
            format!(
                "created ({} variables, {} secrets, {} volumes{})",
                spec.env.len(),
                spec.secrets.len(),
                spec.volumes.len(),
                if spec.stop_first { ", stop-first" } else { "" }
            ),
        );
        if !spec.secrets.is_empty() {
            api.set_secrets(spec).await?;
        }
        if spec.stop_first {
            self.say(
                Some(&name),
                "stop-first: the service is down until its new container is ready",
            );
            self.stop_old(&name, &container).await?;
        }
        self.say(Some(&name), format!("deploying {}", spec.image));
        api.deploy(spec).await?;
        if !spec.domains.is_empty() {
            api.route_domains(spec).await?;
            let domains: Vec<String> = spec.domains.iter().map(ToString::to_string).collect();
            self.say(
                Some(&name),
                format!("Caddy routes {} to it", domains.join(", ")),
            );
        }
        if !spec.stop_first {
            self.stop_old(&name, &container).await?;
        }
        if self.plan.as_ref().is_some_and(|p| p.has_sites(index))
            && self.hand_over_kind() == Some(HandOver::Rebind)
        {
            self.done.push(index);
            self.apply_nginx().await?;
            self.update_fallback().await?;
            self.save().map_err(|e| StepError::new(e.to_string()))?;
            self.say(Some(&name), "its nginx sites are disabled");
        }
        if !api.runs(&spec.project, &spec.service).await? {
            return Err(StepError::new("verification: the service does not run"));
        }
        for domain in &spec.domains {
            if !self.ports.edge.serves(domain).await? {
                return Err(StepError::new(format!(
                    "verification: Caddy does not route {domain} to it"
                )));
            }
        }
        Ok(())
    }

    /// Undoes [`Self::migrate_one`] (best effort; returns what failed).
    async fn restore_one(&mut self, index: usize, spec: &ImportSpec) -> Vec<String> {
        let name = spec.name();
        let container = self.candidate(index).container_name.clone();
        let mut problems = Vec::new();
        let record = self.record(&name).cloned();
        if record.as_ref().is_some_and(|r| r.created) {
            match self
                .ports
                .api
                .delete_service(&spec.project, &spec.service)
                .await
            {
                Ok(()) => {
                    if let Some(r) = self.record(&name) {
                        r.created = false;
                    }
                }
                Err(e) => problems.push(format!("delete the Zefir service: {e}")),
            }
        }
        if let Some(record) = record.filter(|r| r.stopped) {
            let policy = record.restart_policy.as_deref().unwrap_or("no");
            let restarted = match self
                .ports
                .containers
                .set_restart_policy(&container, policy)
                .await
            {
                Ok(()) => self.ports.containers.start(&container).await,
                Err(e) => Err(e),
            };
            match restarted {
                Ok(()) => {
                    if let Some(r) = self.record(&name) {
                        r.stopped = false;
                    }
                }
                Err(e) => problems.push(format!("start `{container}`: {e}")),
            }
        }
        if let Some(at) = self.done.iter().position(|&d| d == index) {
            self.done.remove(at);
            if let Err(e) = self.apply_nginx().await {
                problems.push(format!("restore its nginx sites: {e}"));
            }
            if let Err(e) = self.update_fallback().await {
                problems.push(format!("route its domains to nginx: {e}"));
            }
        }
        problems
    }

    /// Stops nginx when it serves nothing any more, and reports.
    async fn finish(mut self) -> Result<MigrationOutcome, MigrationError> {
        let idle = self.hand_over_kind() == Some(HandOver::Rebind)
            && self
                .plan
                .as_ref()
                .is_some_and(|p| p.kept_hosts(&self.done).is_empty());
        if idle {
            let mut problems = Vec::new();
            if let Err(e) = self.ports.edge.remove_fallback().await {
                problems.push(e.to_string());
            } else if let Some(record) = self.nginx_record() {
                record.fallback = false;
            }
            if let Some(nginx) = &self.nginx {
                match nginx.stop().await {
                    Ok(restore) => {
                        if let Some(record) = self.nginx_record() {
                            record.stopped = true;
                            record.restore = restore;
                        }
                        self.say(
                            None,
                            "nginx serves no domain any more: stopped and disabled (`zefir migrate rollback` starts it again)",
                        );
                    }
                    Err(e) => problems.push(e.to_string()),
                }
            }
            if !problems.is_empty() {
                self.say(
                    None,
                    format!(
                        "nginx serves nothing, but stopping it failed: {}",
                        problems.join("; ")
                    ),
                );
            }
        }
        self.save()?;
        if !self.outcome.migrated.is_empty() {
            self.say(
                None,
                format!(
                    "done; the old containers are stopped, not removed: `zefir migrate finalize` removes them, `zefir migrate rollback --backup {}` undoes the migration",
                    self.dir.display()
                ),
            );
        }
        Ok(self.outcome)
    }
}
