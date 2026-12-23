//! Builds on the server (plan 0009): a queue worked one build at a time on
//! the Control Plane's own node (the only node GitHub-source services may be
//! placed on), the live and stored logs (redacted), the deployment of each
//! built image pinned by its image id, and cleanup.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::os::unix::fs::DirBuilderExt as _;
use std::path::Path;
use std::sync::{Arc, Mutex};

use tokio::sync::{broadcast, mpsc};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use zefir_domain::naming::labels;
use zefir_domain::output::redact;
use zefir_domain::ports::{BuildLogSink, BuildSecrets, BuildSpec, Labels};
use zefir_domain::{
    Build, BuildId, BuildStatus, BuildTrigger, CommitInfo, DeployTrigger, EnvKey, GitSource,
    ImageRef, LogTail, NodeId, PlacementTargets, Project, Secret, SecretScope, SecretValue,
    Service, ServiceId, build_tag, resolve,
};
use zeroize::Zeroizing;

use super::github::{BuildPorts, upstream};
use super::{AppError, ControlPlane, Rollout};

/// Lines a live log subscriber may lag behind before it skips some.
const LIVE_CAPACITY: usize = 1024;

/// GitHub sources and builds: their ports, the queue and the live logs.
pub(super) struct Builds {
    pub(super) ports: BuildPorts,
    queue: mpsc::UnboundedSender<BuildId>,
    receiver: Mutex<Option<mpsc::UnboundedReceiver<BuildId>>>,
    live: Mutex<HashMap<BuildId, Arc<LiveLog>>>,
}

impl Builds {
    pub(super) fn new(ports: BuildPorts) -> Self {
        let (queue, receiver) = mpsc::unbounded_channel();
        Self {
            ports,
            queue,
            receiver: Mutex::new(Some(receiver)),
            live: Mutex::new(HashMap::new()),
        }
    }

    fn live(&self, id: BuildId) -> Arc<LiveLog> {
        let mut live = self
            .live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Arc::clone(
            live.entry(id)
                .or_insert_with(|| Arc::new(LiveLog::new(self.ports.options.log_max_bytes))),
        )
    }

    fn finish(&self, id: BuildId) {
        self.live
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
    }
}

/// A running build's log: the kept tail and the subscribers of new lines.
struct LiveLog {
    tail: Mutex<LogTail>,
    lines: broadcast::Sender<String>,
}

impl LiveLog {
    fn new(max_bytes: usize) -> Self {
        Self {
            tail: Mutex::new(LogTail::new(max_bytes)),
            lines: broadcast::channel(LIVE_CAPACITY).0,
        }
    }

    fn push(&self, line: &str) {
        let mut tail = self
            .tail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let kept = tail.push(line);
        // Sent under the lock, so a new subscriber sees each line once.
        let _ = self.lines.send(kept);
    }

    fn text(&self) -> String {
        self.tail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .text()
    }

    fn subscribe(&self) -> (Vec<String>, broadcast::Receiver<String>) {
        let tail = self
            .tail
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (
            tail.lines().map(str::to_owned).collect(),
            self.lines.subscribe(),
        )
    }
}

/// Writes build output to a [`LiveLog`] with every secret value redacted.
struct RedactingSink {
    live: Arc<LiveLog>,
    secrets: Vec<Zeroizing<String>>,
}

impl BuildLogSink for RedactingSink {
    fn line(&self, line: &str) {
        let redacted = redact(line, &self.secrets);
        self.live.push(&redacted);
    }
}

/// A build's log for a reader: the lines so far and, while it runs, the new
/// ones as they come.
pub struct BuildLog {
    /// The build when the log was opened.
    pub build: Build,
    /// The lines so far.
    pub lines: Vec<String>,
    /// New lines while the build runs (closed when it ends); `None` once it
    /// ended.
    pub live: Option<broadcast::Receiver<String>>,
}

/// A source change requested by a service body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum SourceChange {
    /// Leave it.
    Keep,
    /// Deploy images (remove the Git source).
    Image,
    /// Build from GitHub.
    Github(GitSource),
}

/// Why a build stopped early.
struct Failure(String);

impl From<AppError> for Failure {
    fn from(err: AppError) -> Self {
        Self(err.to_string())
    }
}

impl ControlPlane {
    /// The node GitHub-source services build and run on: the placement must
    /// resolve to exactly the Control Plane's own node.
    pub(super) async fn build_node(&self, service: &Service) -> Result<NodeId, AppError> {
        let local = self.fleet.local().ok_or_else(|| {
            AppError::Unavailable(
                "builds run on the Control Plane's own node: start it with --with-agent".to_owned(),
            )
        })?;
        let views = self.node_views().await?;
        let nodes = resolve(service.placement.as_ref(), &PlacementTargets::all(), &views)?;
        if nodes != [local.id] {
            return Err(AppError::BadRequest(format!(
                "a service built from GitHub must run on this Control Plane's node only \
                 (`node:{}`): builds on other nodes are not supported yet",
                local.name
            )));
        }
        Ok(local.id)
    }

    /// Checks a requested Git source against the installations and the
    /// placement of `service` (before anything is saved).
    pub(super) async fn check_source(
        &self,
        service: &Service,
        change: &SourceChange,
    ) -> Result<(), AppError> {
        let SourceChange::Github(source) = change else {
            return Ok(());
        };
        source.validate()?;
        self.builds()?;
        let (installation, app) = self.installation(source.installation_id).await?;
        if app.id != source.app_id {
            return Err(AppError::BadRequest(format!(
                "installation {} belongs to another GitHub app",
                installation.id
            )));
        }
        if installation.suspended {
            return Err(AppError::Conflict(format!(
                "the GitHub installation on `{}` is suspended",
                installation.account
            )));
        }
        self.build_node(service).await?;
        Ok(())
    }

    /// Saves a source change of a service.
    pub(super) async fn store_source(
        &self,
        service: ServiceId,
        change: &SourceChange,
    ) -> Result<(), AppError> {
        match change {
            SourceChange::Keep => {}
            SourceChange::Image => {
                if let Some(builds) = &self.builds {
                    builds.ports.sources.delete(service).await?;
                }
            }
            SourceChange::Github(source) => {
                self.builds()?.ports.sources.set(service, source).await?;
            }
        }
        Ok(())
    }

    /// The Git source of a service and its last build, `None` for a service
    /// that deploys images (or when GitHub sources are off).
    ///
    /// # Errors
    ///
    /// Storage failures.
    pub async fn service_source(
        &self,
        service: ServiceId,
    ) -> Result<Option<(GitSource, Option<Build>)>, AppError> {
        let Some(builds) = &self.builds else {
            return Ok(None);
        };
        let Some(source) = builds.ports.sources.get(service).await? else {
            return Ok(None);
        };
        let last = builds
            .ports
            .builds
            .list_by_service(service, 1)
            .await?
            .into_iter()
            .next();
        Ok(Some((source, last)))
    }

    /// Queues a build of a service's branch head, or of `commit` (a full
    /// SHA, a short one or any ref GitHub resolves), and, when `deploy`, its
    /// deployment once built.
    ///
    /// # Errors
    ///
    /// `NotFound` service or commit, `Conflict` for a service without a
    /// GitHub source, the errors of [`Self::build_node`], `Upstream` GitHub
    /// failures.
    pub async fn trigger_build(
        &self,
        project: &str,
        service: &str,
        commit: Option<&str>,
        deploy: bool,
    ) -> Result<Build, AppError> {
        let (_, service) = self.find_service(project, service).await?;
        let ports = &self.builds()?.ports;
        let source = ports.sources.get(service.id).await?.ok_or_else(|| {
            AppError::Conflict(format!(
                "service `{}` deploys images: it has no GitHub source",
                service.name
            ))
        })?;
        let (_, app) = self.installation(source.installation_id).await?;
        let reference = commit
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .unwrap_or(source.branch.as_str());
        let info = ports
            .api
            .commit(
                &self.app_auth(&app)?,
                source.installation_id,
                &source.repository,
                reference,
            )
            .await
            .map_err(upstream)?;
        self.queue_build(&service, &source, info, BuildTrigger::Manual, deploy)
            .await
    }

    /// Records a queued build and hands it to the worker. A build of the
    /// same service still waiting is cancelled (superseded).
    pub(super) async fn queue_build(
        &self,
        service: &Service,
        source: &GitSource,
        commit: CommitInfo,
        trigger: BuildTrigger,
        deploy: bool,
    ) -> Result<Build, AppError> {
        let builds = self.builds()?;
        if builds.ports.builder.is_none() {
            return Err(AppError::Unavailable(
                "builds run on the Control Plane's own node: start it with --with-agent".to_owned(),
            ));
        }
        let node = self.build_node(service).await?;
        let now = self.clock.now();
        for mut waiting in builds.ports.builds.list_unfinished().await? {
            if waiting.service_id == service.id && waiting.status == BuildStatus::Queued {
                let reason = format!("superseded by {}", commit.sha.short());
                if waiting
                    .transition(BuildStatus::Cancelled, now, Some(reason))
                    .is_ok()
                {
                    builds.ports.builds.update(&waiting).await?;
                    builds
                        .live(waiting.id)
                        .push("cancelled: a newer commit was queued");
                    builds.finish(waiting.id);
                }
            }
        }
        let build = Build::queued(
            service.id,
            Some(node),
            trigger,
            commit,
            source.branch.clone(),
            deploy,
            now,
        );
        builds.ports.builds.insert(&build).await?;
        builds.live(build.id).push(&format!(
            "queued: {} of {}@{} ({trigger})",
            if deploy { "build and deploy" } else { "build" },
            source.repository,
            build.commit.sha.short()
        ));
        builds
            .queue
            .send(build.id)
            .map_err(|_| AppError::Unavailable("the build worker is not running".to_owned()))?;
        info!(build = %build.id, service = %service.name, commit = %build.commit.sha, "build queued");
        Ok(build)
    }

    /// One build.
    ///
    /// # Errors
    ///
    /// `NotFound`.
    pub async fn build(&self, id: &str) -> Result<Build, AppError> {
        let id: BuildId = id.parse()?;
        self.builds()?
            .ports
            .builds
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("build `{id}`")))
    }

    /// The last `limit` builds of a service, newest first.
    ///
    /// # Errors
    ///
    /// `NotFound` service.
    pub async fn service_builds(
        &self,
        project: &str,
        service: &str,
        limit: usize,
    ) -> Result<Vec<Build>, AppError> {
        let (_, service) = self.find_service(project, service).await?;
        Ok(self
            .builds()?
            .ports
            .builds
            .list_by_service(service.id, limit)
            .await?)
    }

    /// The last `limit` builds of every service, newest first.
    ///
    /// # Errors
    ///
    /// Storage failures.
    pub async fn recent_builds(&self, limit: usize) -> Result<Vec<Build>, AppError> {
        Ok(self.builds()?.ports.builds.list_recent(limit).await?)
    }

    /// The log of a build: live while it runs, stored afterwards.
    ///
    /// # Errors
    ///
    /// `NotFound`.
    pub async fn build_log(&self, id: &str) -> Result<BuildLog, AppError> {
        let build = self.build(id).await?;
        let builds = self.builds()?;
        if !build.status.is_terminal() {
            let live = builds
                .live
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(&build.id)
                .cloned();
            if let Some(live) = live {
                let (lines, receiver) = live.subscribe();
                return Ok(BuildLog {
                    build,
                    lines,
                    live: Some(receiver),
                });
            }
        }
        let text = builds.ports.builds.log(build.id).await?;
        Ok(BuildLog {
            build,
            lines: text.lines().map(str::to_owned).collect(),
            live: None,
        })
    }

    /// Marks the builds a previous process left unfinished as failed. Call
    /// once at startup, before [`Self::run_builds`].
    ///
    /// # Errors
    ///
    /// Storage failures.
    pub async fn recover_builds(&self) -> Result<usize, AppError> {
        let Some(builds) = &self.builds else {
            return Ok(0);
        };
        let unfinished = builds.ports.builds.list_unfinished().await?;
        let now = self.clock.now();
        for mut build in unfinished.iter().cloned() {
            if build
                .transition(
                    BuildStatus::Failed,
                    now,
                    Some("interrupted by a restart of the Control Plane".to_owned()),
                )
                .is_ok()
            {
                builds.ports.builds.update(&build).await?;
            }
        }
        Ok(unfinished.len())
    }

    /// Runs queued builds one at a time until `shutdown` (a running build is
    /// then cancelled and fails).
    pub async fn run_builds(self: Arc<Self>, shutdown: CancellationToken) {
        let Some(builds) = &self.builds else {
            return;
        };
        let Some(mut receiver) = builds
            .receiver
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
        else {
            return;
        };
        loop {
            let id = tokio::select! {
                () = shutdown.cancelled() => return,
                id = receiver.recv() => match id {
                    Some(id) => id,
                    None => return,
                },
            };
            self.execute_build(id, &shutdown).await;
        }
    }

    async fn execute_build(&self, id: BuildId, shutdown: &CancellationToken) {
        let Some(builds) = &self.builds else {
            return;
        };
        let ports = &builds.ports;
        let mut build = match ports.builds.get(id).await {
            Ok(Some(build)) if build.status == BuildStatus::Queued => build,
            Ok(_) => return,
            Err(err) => {
                warn!(build = %id, error = %err, "cannot load a queued build");
                return;
            }
        };
        let live = builds.live(id);
        let dir = ports.options.work_dir.join(id.to_string());
        // The log is saved by its own task: awaiting storage in a `select!`
        // arm while the steps hold the (single) connection would deadlock.
        let flushing = CancellationToken::new();
        let flusher = {
            let (repo, live, stop) = (
                Arc::clone(&ports.builds),
                Arc::clone(&live),
                flushing.clone(),
            );
            let every = ports.options.flush_interval;
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(every);
                loop {
                    tokio::select! {
                        () = stop.cancelled() => return,
                        _ = tick.tick() => {
                            if let Err(err) = repo.set_log(id, &live.text()).await {
                                warn!(build = %id, error = %err, "cannot save a build log");
                            }
                        }
                    }
                }
            })
        };
        let outcome = tokio::select! {
            outcome = self.build_steps(&mut build, &live, &dir) => outcome,
            () = shutdown.cancelled() => {
                Err(Failure("cancelled: the Control Plane is stopping".to_owned()))
            }
        };
        flushing.cancel();
        let _ = flusher.await;
        if let Err(err) = tokio::fs::remove_dir_all(&dir).await
            && err.kind() != std::io::ErrorKind::NotFound
        {
            warn!(build = %id, error = %err, "cannot remove a build directory");
        }
        let now = self.clock.now();
        if let Err(Failure(reason)) = outcome {
            live.push(&format!("build failed: {reason}"));
            if !build.status.is_terminal() {
                let _ = build.transition(BuildStatus::Failed, now, Some(reason.clone()));
            } else if build.error.is_none() {
                build.error = Some(reason.clone());
            }
            warn!(build = %id, reason = %reason, "build failed");
        }
        if let Err(err) = ports.builds.update(&build).await {
            warn!(build = %id, error = %err, "cannot save a build");
        }
        if let Err(err) = ports.builds.set_log(id, &live.text()).await {
            warn!(build = %id, error = %err, "cannot save a build log");
        }
        builds.finish(id);
        self.clean_up_builds(build.service_id).await;
    }

    async fn build_steps(
        &self,
        build: &mut Build,
        live: &Arc<LiveLog>,
        dir: &Path,
    ) -> Result<(), Failure> {
        let ports = &self.builds()?.ports;
        let builder = ports
            .builder
            .clone()
            .ok_or_else(|| Failure("no builder on this node".to_owned()))?;
        let service = self
            .repos
            .services
            .get(build.service_id)
            .await
            .map_err(AppError::from)?
            .ok_or_else(|| Failure("the service was deleted".to_owned()))?;
        let project = self
            .repos
            .projects
            .get(service.project_id)
            .await
            .map_err(AppError::from)?
            .ok_or_else(|| Failure("the project was deleted".to_owned()))?;
        let source = ports
            .sources
            .get(service.id)
            .await
            .map_err(AppError::from)?
            .ok_or_else(|| Failure("the service no longer builds from GitHub".to_owned()))?;
        self.build_node(&service).await?;
        let (_, app) = self.installation(source.installation_id).await?;
        let auth = self.app_auth(&app)?;
        let (secrets, build_secrets) = self.build_secrets(&project, &service, &source).await?;
        let sink = RedactingSink {
            live: Arc::clone(live),
            secrets,
        };

        self.step(build, BuildStatus::Fetching).await?;
        sink.line(&format!(
            "fetching {}@{} ({})",
            source.repository,
            build.commit.sha.short(),
            build.commit.title().unwrap_or("no message")
        ));
        prepare_dir(dir)
            .map_err(|e| Failure(format!("cannot prepare the build directory: {e}")))?;
        let archive = dir.join("source.tar.gz");
        let download = ports.api.download_tarball(
            &auth,
            source.installation_id,
            &source.repository,
            &build.commit.sha,
            archive.clone(),
            ports.options.max_source_bytes,
        );
        let size = tokio::time::timeout(ports.options.timeout, download)
            .await
            .map_err(|_| Failure("timed out downloading the source".to_owned()))?
            .map_err(|e| Failure(format!("cannot download the source: {e}")))?;
        sink.line(&format!("downloaded {size} bytes"));

        self.step(build, BuildStatus::Building).await?;
        let tag = build_tag(&project.name, &service.name, &build.commit.sha)
            .map_err(|e| Failure(e.to_string()))?;
        let spec = BuildSpec {
            source_archive: archive,
            work_dir: dir.to_path_buf(),
            context: source.context.clone(),
            dockerfile: source
                .dockerfile_in_context()
                .map_err(|e| Failure(e.to_string()))?,
            tag: tag.clone(),
            labels: build_labels(&project, &service, build.id),
            build_args: source
                .build_args
                .iter()
                .map(|(k, v)| (k.to_string(), v.clone()))
                .collect(),
            max_context_bytes: ports.options.max_source_bytes,
        };
        let image_id = tokio::time::timeout(
            ports.options.timeout,
            builder.build(&spec, &build_secrets, &sink),
        )
        .await
        .map_err(|_| {
            Failure(format!(
                "timed out after {} minutes",
                ports.options.timeout.as_secs() / 60
            ))
        })?
        .map_err(|e| Failure(e.to_string()))?;
        build.image = Some(tag.clone());
        build.image_id = Some(image_id.clone());
        self.step(build, BuildStatus::Succeeded).await?;
        info!(build = %build.id, image = %tag, id = %image_id, "image built");
        if build.deploy {
            self.deploy_build(build, project, service, (tag, image_id), &sink)
                .await;
        }
        Ok(())
    }

    /// Queues the deployment of a built image; a refusal (another
    /// deployment running, the service shed) is the build's error.
    async fn deploy_build(
        &self,
        build: &mut Build,
        project: Project,
        service: Service,
        (tag, image_id): (ImageRef, ImageRef),
        sink: &RedactingSink,
    ) {
        let trigger = match build.trigger {
            BuildTrigger::Push => DeployTrigger::Webhook,
            BuildTrigger::Manual => DeployTrigger::Manual,
        };
        match self
            .queue_built(project, service, tag, image_id, trigger)
            .await
        {
            Ok(rollout) => {
                build.rollout_id = Some(rollout.id);
                build.release_id = rollout.first().map(|d| d.release_id);
                sink.line(&format!("deployment queued: rollout {}", rollout.id));
            }
            Err(err) => {
                let reason = format!("built, but the deployment could not be queued: {err}");
                sink.line(&reason);
                build.error = Some(reason);
            }
        }
    }

    async fn step(&self, build: &mut Build, to: BuildStatus) -> Result<(), Failure> {
        build
            .transition(to, self.clock.now(), None)
            .map_err(|e| Failure(e.to_string()))?;
        self.builds()?
            .ports
            .builds
            .update(build)
            .await
            .map_err(AppError::from)?;
        Ok(())
    }

    /// Every opened secret value of the service and its project (for
    /// redaction), and the build secrets the source asks for.
    async fn build_secrets(
        &self,
        project: &Project,
        service: &Service,
        source: &GitSource,
    ) -> Result<(Vec<Zeroizing<String>>, BuildSecrets), Failure> {
        let mut by_key: BTreeMap<EnvKey, Secret> = BTreeMap::new();
        for scope in [
            SecretScope::Project(project.id),
            SecretScope::Service(service.id),
        ] {
            for secret in self
                .repos
                .secrets
                .list(scope)
                .await
                .map_err(AppError::from)?
            {
                by_key.insert(secret.key.clone(), secret);
            }
        }
        let mut values = Vec::new();
        let mut opened: BTreeMap<EnvKey, SecretValue> = BTreeMap::new();
        for (key, secret) in &by_key {
            let value = self
                .cipher
                .open(&secret.sealed, &secret.scope.associated_data(key))
                .map_err(|e| Failure(format!("secret `{key}` does not open: {e}")))?;
            values.push(Zeroizing::new(
                String::from_utf8_lossy(value.expose()).into_owned(),
            ));
            opened.insert(key.clone(), value);
        }
        let mut build_secrets = BuildSecrets::new();
        for key in &source.build_secrets {
            let value = opened.get(key).ok_or_else(|| {
                Failure(format!(
                    "build secret `{key}` is not set on the service or its project"
                ))
            })?;
            build_secrets.insert(key.to_string(), value.clone());
        }
        Ok((values, build_secrets))
    }

    /// Removes the images of a service's older builds (beyond the newest
    /// `keep_images`) unless a retained release uses them, then prunes the
    /// build cache. Failures are logged.
    async fn clean_up_builds(&self, service: ServiceId) {
        let Some(builds) = &self.builds else {
            return;
        };
        let ports = &builds.ports;
        let Some(builder) = &ports.builder else {
            return;
        };
        let result = async {
            let retained: BTreeSet<String> = self
                .repos
                .releases
                .retained_images(self.options.retained_releases)
                .await?
                .into_iter()
                .map(|image| image.as_str().to_owned())
                .collect();
            let built: Vec<Build> = ports
                .builds
                .list_by_service(service, 100)
                .await?
                .into_iter()
                .filter(|b| b.status == BuildStatus::Succeeded && b.image.is_some())
                .collect();
            let keep: BTreeSet<&str> = built
                .iter()
                .take(ports.options.keep_images)
                .filter_map(|b| b.image.as_ref().map(ImageRef::as_str))
                .collect();
            for old in built.iter().skip(ports.options.keep_images) {
                let (Some(tag), Some(id)) = (&old.image, &old.image_id) else {
                    continue;
                };
                // A newer build of the same commit reuses the tag.
                if keep.contains(tag.as_str())
                    || retained.contains(tag.as_str())
                    || retained.contains(id.as_str())
                {
                    continue;
                }
                if let Err(err) = builder.remove_image(tag).await {
                    warn!(image = %tag, error = %err, "cannot remove an old build image");
                }
            }
            Ok::<_, AppError>(())
        }
        .await;
        if let Err(err) = result {
            warn!(error = %err, "build cleanup failed");
        }
        match builder.prune_cache(ports.options.cache_max_bytes).await {
            Ok(0) => {}
            Ok(freed) => info!(bytes = freed, "build cache pruned"),
            Err(err) => warn!(error = %err, "cannot prune the build cache"),
        }
    }

    /// The deployment of a built image: a release of the tag pinned to the
    /// image id, rolled out like any other.
    pub(super) async fn queue_built(
        &self,
        project: Project,
        service: Service,
        tag: ImageRef,
        image_id: ImageRef,
        trigger: DeployTrigger,
    ) -> Result<Rollout, AppError> {
        self.queue_pinned(project, service, tag, image_id, trigger)
            .await
    }
}

/// The labels of a built image: managed by Zefir, its build, project and
/// service.
fn build_labels(project: &Project, service: &Service, build: BuildId) -> Labels {
    Labels::from([
        (labels::MANAGED.to_owned(), "true".to_owned()),
        (labels::BUILD.to_owned(), build.to_string()),
        (labels::PROJECT.to_owned(), project.name.to_string()),
        (labels::SERVICE.to_owned(), service.name.to_string()),
        (labels::SERVICE_ID.to_owned(), service.id.to_string()),
    ])
}

/// A fresh private (`0700`) directory at `dir`.
fn prepare_dir(dir: &Path) -> std::io::Result<()> {
    if dir.exists() {
        std::fs::remove_dir_all(dir)?;
    }
    if let Some(parent) = dir.parent() {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
    }
    std::fs::DirBuilder::new().mode(0o700).create(dir)
}
