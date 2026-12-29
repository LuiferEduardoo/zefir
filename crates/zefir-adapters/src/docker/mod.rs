//! [`ContainerRuntime`] implemented with the Docker Engine API (bollard).
//!
//! # Ownership
//!
//! [`DockerRuntime`] stamps every network and container it creates with
//! `dev.zefir.managed=true` plus its optional *scope labels*, and refuses to modify,
//! inspect, stream or list anything that does not carry all of them. Scope labels let
//! several independent runtimes share one Docker daemon without seeing each other's
//! resources; integration tests use `dev.zefir.test=true`.
//!
//! # Volumes
//!
//! A container's named volumes are created before it, labeled with the
//! ownership labels, when they do not exist; an existing volume (managed or
//! not: a migrated workload keeps its data) is mounted as-is. This runtime
//! never removes a volume. Bind mounts are checked against the runtime's
//! [`BindPolicy`] twice: as written, and again on the path Docker will mount
//! once symlinks are resolved (when this process can see it). Their source must
//! exist: Docker does not create it.

#[cfg(feature = "builder")]
mod build;
#[cfg(feature = "builder")]
mod context;
mod convert;
mod exec;

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
use bollard::Docker;
use bollard::auth::DockerCredentials;
use bollard::models::{
    ContainerCreateBody, EndpointSettings, HostConfig, Mount, MountBindOptions, MountType,
    NetworkConnectRequest, NetworkCreateRequest, NetworkingConfig, PortBinding,
    VolumeCreateRequest,
};
use bollard::query_parameters::{
    CreateContainerOptions, CreateImageOptions, EventsOptions, InspectContainerOptions,
    InspectImageOptions, InspectNetworkOptions, ListContainersOptions, LogsOptions,
    PruneImagesOptions, RemoveContainerOptions, RemoveImageOptions, StartContainerOptions,
    StatsOptions, StopContainerOptions, WaitContainerOptions,
};
use futures_util::{StreamExt, TryFutureExt, TryStreamExt, future};
use zefir_domain::naming::labels;
use zefir_domain::ports::{
    BoxStream, ContainerEvent, ContainerId, ContainerInfo, ContainerRuntime, ContainerSpec,
    ContainerStats, ImagePruneFilter, Labels, LogLine, LogOptions, LogStream, NetworkSpec,
    PortProtocol, PruneReport, RuntimeError,
};
use zefir_domain::{BindPolicy, HostPath, ImageRef, RegistryAuth, Service, Volume, VolumeSource};

#[cfg(feature = "builder")]
pub use self::build::{BuilderMode, ClassicLimits, DockerBuilder};
#[cfg(feature = "builder")]
pub use self::context::prepare_context;
use self::convert::{is_not_found, map_err, split_log_line, to_hash_map};

/// Request timeout for the Docker client. It must outlast the longest stop grace
/// period, because `stop` only returns once the container is down.
const CLIENT_TIMEOUT: Duration = Duration::from_secs(Service::MAX_STOP_GRACE.as_secs() + 60);

/// A [`ContainerRuntime`] backed by a Docker daemon.
#[derive(Debug, Clone)]
pub struct DockerRuntime {
    docker: Docker,
    /// `dev.zefir.managed=true` plus the scope labels.
    ownership: Labels,
    /// The host paths service bind mounts may use.
    bind_policy: BindPolicy,
}

impl DockerRuntime {
    /// Connects to the local Docker daemon (honors `DOCKER_HOST`, defaults to the Unix
    /// socket).
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::Unavailable`] if the client cannot be configured. The
    /// daemon itself is only contacted on the first call.
    pub fn connect_local() -> Result<Self, RuntimeError> {
        let docker = Docker::connect_with_local_defaults()
            .map_err(|e| RuntimeError::Unavailable(e.to_string()))?
            .with_timeout(CLIENT_TIMEOUT);
        Ok(Self::new(docker))
    }

    /// Wraps an existing bollard client.
    #[must_use]
    pub fn new(docker: Docker) -> Self {
        Self {
            docker,
            ownership: Labels::from([(labels::MANAGED.to_owned(), "true".to_owned())]),
            bind_policy: BindPolicy::standard(),
        }
    }

    /// Replaces the standard [`BindPolicy`] (for example to also deny the node's
    /// own data directory).
    #[must_use]
    pub fn with_bind_policy(mut self, policy: BindPolicy) -> Self {
        self.bind_policy = policy;
        self
    }

    /// Adds scope labels: they are stamped on everything this runtime creates and
    /// required on everything it touches.
    #[must_use]
    pub fn with_scope_labels(mut self, scope: Labels) -> Self {
        self.ownership.extend(scope);
        self
    }

    /// The labels that mark a resource as owned by this runtime.
    #[must_use]
    pub fn ownership_labels(&self) -> &Labels {
        &self.ownership
    }

    /// Checks the daemon is reachable.
    ///
    /// # Errors
    ///
    /// Returns [`RuntimeError::Unavailable`] if it is not.
    pub async fn ping(&self) -> Result<(), RuntimeError> {
        self.docker
            .ping()
            .await
            .map(drop)
            .map_err(|e| RuntimeError::Unavailable(e.to_string()))
    }

    fn owns(&self, labels: Option<&HashMap<String, String>>) -> bool {
        labels.is_some_and(|labels| {
            self.ownership
                .iter()
                .all(|(k, v)| labels.get(k).is_some_and(|actual| actual == v))
        })
    }

    fn label_filters(&self, extra: &Labels) -> HashMap<String, Vec<String>> {
        let labels = self
            .ownership
            .iter()
            .chain(extra)
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        HashMap::from([("label".to_owned(), labels)])
    }

    /// Inspects a container, failing unless it exists and is owned by this runtime.
    async fn managed_container(
        &self,
        name: &str,
    ) -> Result<bollard::models::ContainerInspectResponse, RuntimeError> {
        let inspect = self
            .docker
            .inspect_container(name, None::<InspectContainerOptions>)
            .await
            .map_err(|e| map_err(e, &format!("container `{name}`")))?;
        let owned = self.owns(inspect.config.as_ref().and_then(|c| c.labels.as_ref()));
        if owned {
            Ok(inspect)
        } else {
            Err(RuntimeError::NotManaged(format!("container `{name}`")))
        }
    }

    /// Inspects a network: `Ok(None)` if missing, an error unless owned.
    async fn managed_network(
        &self,
        name: &str,
    ) -> Result<Option<bollard::models::NetworkInspect>, RuntimeError> {
        match self
            .docker
            .inspect_network(name, None::<InspectNetworkOptions>)
            .await
        {
            Ok(network) if self.owns(network.labels.as_ref()) => Ok(Some(network)),
            Ok(_) => Err(RuntimeError::NotManaged(format!("network `{name}`"))),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(map_err(e, &format!("network `{name}`"))),
        }
    }

    fn container_body(&self, spec: &ContainerSpec) -> ContainerCreateBody {
        let mut labels = to_hash_map(&spec.labels);
        labels.extend(to_hash_map(&self.ownership));

        let port_key = |port: &zefir_domain::ports::PublishedPort| {
            let proto = match port.protocol {
                PortProtocol::Tcp => "tcp",
                PortProtocol::Udp => "udp",
            };
            format!("{}/{proto}", port.container_port)
        };
        let mut port_bindings: HashMap<String, Option<Vec<PortBinding>>> = HashMap::new();
        for port in &spec.published_ports {
            port_bindings
                .entry(port_key(port))
                .or_default()
                .get_or_insert_with(Vec::new)
                .push(PortBinding {
                    host_ip: Some(port.host_ip.to_string()),
                    host_port: Some(if port.host_port == 0 {
                        String::new()
                    } else {
                        port.host_port.to_string()
                    }),
                });
        }

        let primary = spec.networks.first();
        ContainerCreateBody {
            image: Some(spec.image.as_str().to_owned()),
            cmd: spec.cmd.clone(),
            env: Some(spec.env.iter().map(|(k, v)| format!("{k}={v}")).collect()),
            labels: Some(labels),
            exposed_ports: (!port_bindings.is_empty())
                .then(|| port_bindings.keys().cloned().collect()),
            stop_timeout: Some(i64::try_from(spec.stop_grace.as_secs()).unwrap_or(i64::MAX)),
            host_config: Some(HostConfig {
                network_mode: primary.map(|n| n.network.clone()),
                binds: (!spec.mounts.is_empty()).then(|| {
                    spec.mounts
                        .iter()
                        .map(|m| {
                            let mode = if m.read_only { ":ro" } else { "" };
                            format!("{}:{}{mode}", m.source.display(), m.target)
                        })
                        .collect()
                }),
                mounts: (!spec.volumes.is_empty())
                    .then(|| spec.volumes.iter().map(volume_mount).collect()),
                port_bindings: (!port_bindings.is_empty()).then_some(port_bindings),
                restart_policy: Some(convert::restart_policy(spec.restart_policy)),
                memory: spec
                    .memory_limit_bytes
                    .map(|m| i64::try_from(m).unwrap_or(i64::MAX)),
                ..Default::default()
            }),
            networking_config: primary.map(|n| NetworkingConfig {
                endpoints_config: Some(HashMap::from([(
                    n.network.clone(),
                    EndpointSettings {
                        aliases: (!n.aliases.is_empty()).then(|| n.aliases.clone()),
                        ..Default::default()
                    },
                )])),
            }),
            ..Default::default()
        }
    }

    async fn connect_secondary_networks(
        &self,
        id: &str,
        spec: &ContainerSpec,
    ) -> Result<(), RuntimeError> {
        for attachment in spec.networks.iter().skip(1) {
            self.docker
                .connect_network(
                    &attachment.network,
                    NetworkConnectRequest {
                        container: id.to_owned(),
                        endpoint_config: Some(EndpointSettings {
                            aliases: (!attachment.aliases.is_empty())
                                .then(|| attachment.aliases.clone()),
                            ..Default::default()
                        }),
                    },
                )
                .await
                .map_err(|e| map_err(e, &format!("network `{}`", attachment.network)))?;
        }
        Ok(())
    }
}

impl DockerRuntime {
    /// Checks every bind mount of `spec` against the policy, on the path as
    /// written and, when this process can resolve it, on the real path.
    async fn check_binds(&self, spec: &ContainerSpec) -> Result<(), RuntimeError> {
        for volume in &spec.volumes {
            let VolumeSource::Bind(source) = &volume.source else {
                continue;
            };
            self.bind_policy.check(source, volume.read_only)?;
            // Best effort: a path hidden from this process (for example by
            // systemd's `ProtectHome`) is only checked as written.
            let Ok(real) = tokio::fs::canonicalize(source.as_str()).await else {
                continue;
            };
            let real = real.to_str().map(HostPath::new).ok_or_else(|| {
                RuntimeError::Invalid(zefir_domain::ValidationError::new(
                    "bind mount",
                    source.as_str(),
                    "resolves to a path that is not UTF-8",
                ))
            })??;
            if real != *source {
                self.bind_policy.check(&real, volume.read_only)?;
            }
        }
        Ok(())
    }

    /// Creates the missing named volumes of `spec`, labeled with the ownership
    /// labels. Existing volumes are left as they are.
    async fn ensure_volumes(&self, spec: &ContainerSpec) -> Result<(), RuntimeError> {
        for volume in &spec.volumes {
            let VolumeSource::Named(name) = &volume.source else {
                continue;
            };
            let what = format!("volume `{name}`");
            match self.docker.inspect_volume(name.as_str()).await {
                Ok(_) => continue,
                Err(e) if is_not_found(&e) => {}
                Err(e) => return Err(map_err(e, &what)),
            }
            // Creating a volume that appeared meanwhile returns it unchanged.
            self.docker
                .create_volume(VolumeCreateRequest {
                    name: Some(name.to_string()),
                    labels: Some(to_hash_map(&self.ownership)),
                    ..Default::default()
                })
                .await
                .map_err(|e| map_err(e, &what))?;
        }
        Ok(())
    }
}

/// The Docker mount of a service volume.
fn volume_mount(volume: &Volume) -> Mount {
    let (typ, bind_options) = match volume.source {
        VolumeSource::Named(_) => (MountType::VOLUME, None),
        VolumeSource::Bind(_) => (
            MountType::BIND,
            // Never create a missing host path (as root).
            Some(MountBindOptions {
                create_mountpoint: Some(false),
                ..Default::default()
            }),
        ),
    };
    Mount {
        target: Some(volume.target.to_string()),
        source: Some(volume.source.to_string()),
        typ: Some(typ),
        read_only: Some(volume.read_only),
        bind_options,
        ..Default::default()
    }
}

/// Docker pulls *every* tag of a repository when none is given, so untagged,
/// undigested references are pinned to `latest`.
fn pull_options(image: &ImageRef) -> CreateImageOptions {
    let reference = image.as_str();
    let last_component = reference.rsplit('/').next().unwrap_or(reference);
    let tag = (!image.has_digest() && !last_component.contains(':')).then(|| "latest".to_owned());
    CreateImageOptions {
        from_image: Some(reference.to_owned()),
        tag,
        ..Default::default()
    }
}

/// The `X-Registry-Auth` credentials of a pull. The plaintext only lives in
/// this short-lived value (bollard's type cannot zeroize it).
///
/// # Errors
///
/// [`RuntimeError::Other`] when the password is not UTF-8 (the Control Plane
/// refuses such passwords, so this never happens in practice).
fn registry_credentials(auth: &RegistryAuth) -> Result<DockerCredentials, RuntimeError> {
    let password = std::str::from_utf8(auth.password.expose()).map_err(|_| {
        RuntimeError::Other(format!(
            "the password of registry `{}` is not UTF-8",
            auth.host
        ))
    })?;
    Ok(DockerCredentials {
        username: Some(auth.username.clone()),
        password: Some(password.to_owned()),
        serveraddress: Some(auth.host.to_string()),
        ..Default::default()
    })
}

#[async_trait]
impl ContainerRuntime for DockerRuntime {
    async fn ensure_network(&self, spec: &NetworkSpec) -> Result<(), RuntimeError> {
        if let Some(existing) = self.managed_network(&spec.name).await? {
            if existing.internal.unwrap_or(false) != spec.internal {
                return Err(RuntimeError::Conflict(format!(
                    "network `{}` exists with internal={}",
                    spec.name, !spec.internal
                )));
            }
            return Ok(());
        }
        let mut labels = to_hash_map(&spec.labels);
        labels.extend(to_hash_map(&self.ownership));
        self.docker
            .create_network(NetworkCreateRequest {
                name: spec.name.clone(),
                driver: Some("bridge".to_owned()),
                internal: Some(spec.internal),
                labels: Some(labels),
                ..Default::default()
            })
            .await
            .map_err(|e| map_err(e, &format!("network `{}`", spec.name)))?;
        Ok(())
    }

    async fn remove_network(&self, name: &str) -> Result<(), RuntimeError> {
        if self.managed_network(name).await?.is_none() {
            return Ok(());
        }
        match self.docker.remove_network(name).await {
            Err(e) if !is_not_found(&e) => Err(map_err(e, &format!("network `{name}`"))),
            _ => Ok(()),
        }
    }

    async fn image_exists(&self, image: &ImageRef) -> Result<bool, RuntimeError> {
        match self
            .docker
            .inspect_image(image.as_str(), None::<InspectImageOptions>)
            .await
        {
            Ok(_) => Ok(true),
            Err(e) if is_not_found(&e) => Ok(false),
            Err(e) => Err(map_err(e, &format!("image `{image}`"))),
        }
    }

    async fn pull_image<'a>(
        &self,
        image: &ImageRef,
        auth: Option<&'a RegistryAuth>,
    ) -> Result<(), RuntimeError> {
        let credentials = auth.map(registry_credentials).transpose()?;
        let mut attempt = 1;
        loop {
            let pulled = self
                .docker
                .create_image(Some(pull_options(image)), None, credentials.clone())
                .try_for_each(|_progress| future::ok(()))
                .await
                .map_err(|e| map_err(e, &format!("image `{image}`")));
            match pulled {
                Err(err) if attempt < PULL_ATTEMPTS && is_transient_pull_error(&err) => {
                    tokio::time::sleep(pull_retry_delay(attempt)).await;
                    attempt += 1;
                }
                result => return result,
            }
        }
    }

    async fn create_container(&self, spec: &ContainerSpec) -> Result<ContainerId, RuntimeError> {
        spec.validate()?;
        self.check_binds(spec).await?;
        // Joining a network modifies it: only join networks we own.
        for attachment in &spec.networks {
            if self.managed_network(&attachment.network).await?.is_none() {
                return Err(RuntimeError::NotFound(format!(
                    "network `{}`",
                    attachment.network
                )));
            }
        }
        self.ensure_volumes(spec).await?;
        let created = self
            .docker
            .create_container(
                Some(CreateContainerOptions {
                    name: Some(spec.name.clone()),
                    ..Default::default()
                }),
                self.container_body(spec),
            )
            .await
            .map_err(|e| map_err(e, &format!("container `{}`", spec.name)))?;

        if let Err(err) = self.connect_secondary_networks(&created.id, spec).await {
            // Do not leave a half-wired container behind.
            let _ = self
                .docker
                .remove_container(
                    &created.id,
                    Some(RemoveContainerOptions {
                        force: true,
                        ..Default::default()
                    }),
                )
                .await;
            return Err(err);
        }
        Ok(ContainerId(created.id))
    }

    async fn start_container(&self, name: &str) -> Result<(), RuntimeError> {
        self.managed_container(name).await?;
        self.docker
            .start_container(name, None::<StartContainerOptions>)
            .await
            .map(drop)
            .map_err(|e| map_err(e, &format!("container `{name}`")))
    }

    async fn stop_container(&self, name: &str, grace: Duration) -> Result<(), RuntimeError> {
        self.managed_container(name).await?;
        let seconds = i32::try_from(grace.as_secs()).unwrap_or(i32::MAX);
        self.docker
            .stop_container(
                name,
                Some(StopContainerOptions {
                    t: Some(seconds),
                    signal: None,
                }),
            )
            .await
            .map(drop)
            .map_err(|e| map_err(e, &format!("container `{name}`")))
    }

    async fn remove_container(&self, name: &str, force: bool) -> Result<(), RuntimeError> {
        match self.managed_container(name).await {
            Err(RuntimeError::NotFound(_)) => return Ok(()),
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        match self
            .docker
            .remove_container(
                name,
                Some(RemoveContainerOptions {
                    force,
                    ..Default::default()
                }),
            )
            .await
        {
            Err(e) if !is_not_found(&e) => Err(map_err(e, &format!("container `{name}`"))),
            _ => Ok(()),
        }
    }

    async fn inspect_container(&self, name: &str) -> Result<Option<ContainerInfo>, RuntimeError> {
        match self.managed_container(name).await {
            Ok(inspect) => Ok(Some(convert::container_info(inspect))),
            Err(RuntimeError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    async fn list_containers(&self, labels: &Labels) -> Result<Vec<ContainerInfo>, RuntimeError> {
        let summaries = self
            .docker
            .list_containers(Some(ListContainersOptions {
                all: true,
                filters: Some(self.label_filters(labels)),
                ..Default::default()
            }))
            .await
            .map_err(|e| map_err(e, "containers"))?;
        let mut infos = Vec::with_capacity(summaries.len());
        for id in summaries.into_iter().filter_map(|s| s.id) {
            // Summaries lack exit codes and restart counts: inspect each container.
            // A container removed in between is simply skipped.
            if let Some(info) = self.inspect_container(&id).await? {
                infos.push(info);
            }
        }
        infos.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(infos)
    }

    fn logs(
        &self,
        name: &str,
        options: LogOptions,
    ) -> BoxStream<'static, Result<LogLine, RuntimeError>> {
        let this = self.clone();
        let name = name.to_owned();
        let since = options.since;
        let docker_options = LogsOptions {
            follow: options.follow,
            stdout: true,
            stderr: true,
            // Docker filters by whole seconds; lines are filtered again below.
            timestamps: true,
            since: options.since.map_or(0, |t| {
                i32::try_from(t.as_millis() / 1_000).unwrap_or(i32::MAX)
            }),
            tail: options
                .tail
                .map_or_else(|| "all".to_owned(), |n| n.to_string()),
            ..Default::default()
        };
        async move {
            this.managed_container(&name).await?;
            let what = format!("container `{name}`");
            Ok(this
                .docker
                .logs(&name, Some(docker_options))
                .map_err(move |e| map_err(e, &what))
                .try_filter_map(move |output| {
                    use bollard::container::LogOutput;
                    let line = match output {
                        LogOutput::StdOut { message } | LogOutput::Console { message } => {
                            Some((LogStream::Stdout, message))
                        }
                        LogOutput::StdErr { message } => Some((LogStream::Stderr, message)),
                        LogOutput::StdIn { .. } => None,
                    };
                    future::ok(line.and_then(|(stream, message)| {
                        let raw = String::from_utf8_lossy(&message);
                        let (at, message) = split_log_line(&raw);
                        if let (Some(since), Some(at)) = (since, at)
                            && at < since
                        {
                            return None;
                        }
                        Some(LogLine {
                            stream,
                            message: message.to_owned(),
                            at,
                        })
                    }))
                }))
        }
        .try_flatten_stream()
        .boxed()
    }

    async fn stats(&self, name: &str) -> Result<ContainerStats, RuntimeError> {
        self.managed_container(name).await?;
        let sample = self
            .docker
            .stats(
                name,
                Some(StatsOptions {
                    stream: false,
                    one_shot: false,
                }),
            )
            .next()
            .await
            .ok_or_else(|| RuntimeError::Other(format!("no stats for container `{name}`")))?
            .map_err(|e| map_err(e, &format!("container `{name}`")))?;
        Ok(convert::container_stats(&sample))
    }

    fn events(&self) -> BoxStream<'static, Result<ContainerEvent, RuntimeError>> {
        let mut filters = self.label_filters(&Labels::new());
        filters.insert("type".to_owned(), vec!["container".to_owned()]);
        // The request is only sent when the stream is first polled; pinning `since` to
        // the call time ensures events emitted in between are not lost. Docker's
        // resolution is one second, so a few earlier events may be replayed.
        let since = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs().to_string())
            .ok();
        self.docker
            .events(Some(EventsOptions {
                since,
                filters: Some(filters),
                ..Default::default()
            }))
            .map_err(|e| map_err(e, "events"))
            .try_filter_map(|message| future::ok(convert::container_event(message)))
            .boxed()
    }

    async fn prune_images(&self, filter: &ImagePruneFilter) -> Result<PruneReport, RuntimeError> {
        let filters = HashMap::from([
            (
                "label".to_owned(),
                filter
                    .labels()
                    .iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect(),
            ),
            (
                "dangling".to_owned(),
                vec![filter.dangling_only().to_string()],
            ),
        ]);
        let response = self
            .docker
            .prune_images(Some(PruneImagesOptions {
                filters: Some(filters),
            }))
            .await
            .map_err(|e| map_err(e, "images"))?;
        Ok(PruneReport {
            deleted: response
                .images_deleted
                .unwrap_or_default()
                .into_iter()
                .filter_map(|item| item.deleted.or(item.untagged))
                .collect(),
            reclaimed_bytes: response
                .space_reclaimed
                .and_then(|b| u64::try_from(b).ok())
                .unwrap_or(0),
        })
    }

    async fn wait_container(&self, name: &str) -> Result<i64, RuntimeError> {
        self.managed_container(name).await?;
        let what = format!("container `{name}`");
        let outcome = self
            .docker
            .wait_container(
                name,
                Some(WaitContainerOptions {
                    condition: "not-running".to_owned(),
                }),
            )
            .next()
            .await;
        match outcome {
            Some(Ok(response)) => Ok(response.status_code),
            // bollard reports non-zero exit codes as errors.
            Some(Err(bollard::errors::Error::DockerContainerWaitError { code, .. })) => Ok(code),
            Some(Err(e)) => Err(map_err(e, &what)),
            None => Err(RuntimeError::Other(format!(
                "{what}: wait returned nothing"
            ))),
        }
    }

    async fn image_digest(&self, image: &ImageRef) -> Result<Option<ImageRef>, RuntimeError> {
        let inspect = self
            .docker
            .inspect_image(image.as_str(), None::<InspectImageOptions>)
            .await
            .map_err(|e| map_err(e, &format!("image `{image}`")))?;
        Ok(matching_digest(
            image,
            inspect.repo_digests.as_deref().unwrap_or_default(),
        ))
    }

    async fn remove_image(&self, image: &ImageRef) -> Result<bool, RuntimeError> {
        match self
            .docker
            .remove_image(
                image.as_str(),
                Some(RemoveImageOptions {
                    force: false,
                    noprune: false,
                    ..Default::default()
                }),
                None,
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(e) if is_not_found(&e) => Ok(false),
            Err(e) => Err(map_err(e, &format!("image `{image}`"))),
        }
    }
}

/// Picks the repo digest of `image`'s repository; Docker lists one per repository
/// the image was pulled from.
fn matching_digest(image: &ImageRef, repo_digests: &[String]) -> Option<ImageRef> {
    let wanted = image.repository();
    // Docker Hub official images are listed without the `docker.io/library/` prefix.
    let normalized = wanted
        .strip_prefix("docker.io/")
        .map_or(wanted, |r| r.strip_prefix("library/").unwrap_or(r));
    repo_digests
        .iter()
        .filter_map(|d| ImageRef::new(d.as_str()).ok())
        .find(|d| d.repository() == wanted || d.repository() == normalized)
}

/// How many times a pull is tried before its error is returned.
const PULL_ATTEMPTS: u32 = 3;

/// The wait before pull attempt `attempt + 1`: 1 s, then 2 s.
fn pull_retry_delay(attempt: u32) -> Duration {
    Duration::from_secs(1 << attempt.saturating_sub(1).min(4))
}

/// Whether a failed pull is worth trying again: the daemon or the registry
/// hiccuped (a dropped connection, a 5xx, containerd failing to commit a
/// blob while another pull writes the same content), as opposed to an image
/// or tag that does not exist or a credential the registry refuses, which
/// fail the same way every time.
fn is_transient_pull_error(err: &RuntimeError) -> bool {
    const PERMANENT: [&str; 8] = [
        "unauthorized",
        "denied",
        "forbidden",
        "not found",
        "manifest unknown",
        "no matching manifest",
        "invalid reference",
        "repository does not exist",
    ];
    const TRANSIENT: [&str; 3] = [
        "failed commit on ref",
        "commit failed",
        "lease does not exist",
    ];
    match err {
        RuntimeError::Unavailable(_) => true,
        RuntimeError::Other(message) => {
            let message = message.to_lowercase();
            // containerd failing to commit pulled content ("failed commit on
            // ref …: commit failed: rename …: no such file or directory", or
            // "… lease does not exist: not found") is a race inside the
            // daemon, whatever words follow.
            TRANSIENT.iter().any(|t| message.contains(t))
                || !PERMANENT.iter().any(|p| message.contains(p))
        }
        RuntimeError::NotFound(_)
        | RuntimeError::NotManaged(_)
        | RuntimeError::Conflict(_)
        | RuntimeError::Invalid(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_transient_pull_errors_are_retried() {
        let other = |m: &str| RuntimeError::Other(m.to_owned());
        // The containerd race seen in CI, a reset connection and a 5xx.
        assert!(is_transient_pull_error(&other(
            "image `x`: failed commit on ref \"manifest-sha256:09f8\": commit failed: rename /var/lib/containerd/ingest/data /var/lib/containerd/blobs/sha256/09f8: no such file or directory"
        )));
        assert!(is_transient_pull_error(&other(
            "image `louislam/uptime-kuma:2.5.13`: failed commit on ref \"attestation-sha256:9739\": commit failed: lease does not exist: not found"
        )));
        assert!(is_transient_pull_error(&other("connection reset by peer")));
        assert!(is_transient_pull_error(&other(
            "Docker returned 502: bad gateway"
        )));
        assert!(is_transient_pull_error(&RuntimeError::Unavailable(
            "socket".into()
        )));
        // Errors that repeat on every attempt.
        assert!(!is_transient_pull_error(&other(
            "Docker returned 500: error from registry: unauthorized"
        )));
        assert!(!is_transient_pull_error(&other(
            "pull access denied for x, repository does not exist"
        )));
        assert!(!is_transient_pull_error(&other("manifest unknown")));
        assert!(!is_transient_pull_error(&RuntimeError::NotFound(
            "image `x:1`".into()
        )));
        assert!(!is_transient_pull_error(&RuntimeError::Conflict(
            "busy".into()
        )));
    }

    #[test]
    fn pull_retries_back_off() {
        assert_eq!(pull_retry_delay(1), Duration::from_secs(1));
        assert_eq!(pull_retry_delay(2), Duration::from_secs(2));
        assert_eq!(pull_retry_delay(40), Duration::from_secs(16));
    }

    #[test]
    fn digests_match_the_image_repository() {
        let digests = vec![
            "ghcr.io/acme/other@sha256:aa".to_owned(),
            "ghcr.io/acme/api@sha256:bb".to_owned(),
        ];
        let image = ImageRef::new("ghcr.io/acme/api:1.0").unwrap();
        assert_eq!(
            matching_digest(&image, &digests).unwrap().as_str(),
            "ghcr.io/acme/api@sha256:bb"
        );
        let hub = ImageRef::new("docker.io/library/nginx:1").unwrap();
        assert_eq!(
            matching_digest(&hub, &["nginx@sha256:cc".to_owned()])
                .unwrap()
                .as_str(),
            "nginx@sha256:cc"
        );
        assert_eq!(matching_digest(&image, &[]), None);
    }

    #[test]
    fn registry_credentials_carry_the_account_and_host() {
        let auth = RegistryAuth {
            host: zefir_domain::RegistryHost::new("ghcr.io").unwrap(),
            username: "acme-bot".to_owned(),
            password: zefir_domain::SecretValue::new("ghp_token"),
        };
        let credentials = registry_credentials(&auth).unwrap();
        assert_eq!(credentials.username.as_deref(), Some("acme-bot"));
        assert_eq!(credentials.password.as_deref(), Some("ghp_token"));
        assert_eq!(credentials.serveraddress.as_deref(), Some("ghcr.io"));
        assert_eq!(credentials.identitytoken, None);
        let binary = RegistryAuth {
            password: zefir_domain::SecretValue::new(vec![0xff]),
            ..auth
        };
        let err = registry_credentials(&binary).unwrap_err().to_string();
        assert!(err.contains("ghcr.io"));
    }

    #[test]
    fn pulls_pin_latest_only_when_untagged() {
        let tag = |r: &str| pull_options(&ImageRef::new(r).unwrap()).tag;
        assert_eq!(tag("traefik/whoami"), Some("latest".into()));
        assert_eq!(tag("localhost:5000/app"), Some("latest".into()));
        assert_eq!(tag("traefik/whoami:v1.10"), None);
        assert_eq!(tag("localhost:5000/app:2"), None);
        assert_eq!(tag("postgres@sha256:abcd"), None);
    }
}
