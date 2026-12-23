//! The container runtime port (implemented with Docker through bollard).
//!
//! # Ownership rule
//!
//! Implementations only ever act on resources labeled
//! [`crate::naming::labels::MANAGED`]. Mutating calls on an unlabeled container or
//! network fail with [`RuntimeError::NotManaged`], listings and event streams are
//! filtered by that label, and image pruning requires a label filter.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::time::Duration;

use async_trait::async_trait;
use thiserror::Error;

use super::BoxStream;
use crate::{EnvVars, ImageRef, RegistryAuth, Timestamp, ValidationError, Volume};

/// Docker labels (`key -> value`).
pub type Labels = BTreeMap<String, String>;

/// The runtime-assigned container id.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ContainerId(pub String);

impl fmt::Display for ContainerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A network to create (or verify) before containers join it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkSpec {
    /// Network name.
    pub name: String,
    /// `internal` networks have no route to the outside world.
    pub internal: bool,
    /// Extra labels (the managed label is always added by the adapter).
    pub labels: Labels,
}

/// A network a container joins, with optional DNS aliases on that network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetworkAttachment {
    /// Network name.
    pub network: String,
    /// Extra DNS names for the container on this network.
    pub aliases: Vec<String>,
}

/// Transport protocol of a published port.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PortProtocol {
    /// TCP.
    #[default]
    Tcp,
    /// UDP (HTTP/3).
    Udp,
}

/// A container port published on the host.
///
/// Only infrastructure containers (the Caddy edge proxy) publish ports. Service
/// containers never do: public services are reached through Caddy on the edge network,
/// internal ones only from their project network.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedPort {
    /// Host interface to bind (for example `127.0.0.1` for the Caddy Admin API).
    pub host_ip: IpAddr,
    /// Host port; `0` lets the runtime pick a free port.
    pub host_port: u16,
    /// Container port.
    pub container_port: NonZeroU16,
    /// Protocol.
    pub protocol: PortProtocol,
}

/// A host path mounted into a container.
///
/// Only infrastructure containers use these (for example the Caddy Admin API
/// socket directory), which is why they bypass the [`crate::BindPolicy`]; service
/// storage is described by [`ContainerSpec::volumes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindMount {
    /// Absolute path on the host.
    pub source: PathBuf,
    /// Absolute path inside the container.
    pub target: String,
    /// Mount read-only.
    pub read_only: bool,
}

/// When the runtime restarts a container on its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RestartPolicy {
    /// Never.
    No,
    /// Always, unless explicitly stopped (survives daemon restarts).
    #[default]
    UnlessStopped,
    /// Only after a non-zero exit, up to `max_retries` times.
    OnFailure {
        /// Maximum number of restarts.
        max_retries: u32,
    },
}

/// Everything needed to create a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerSpec {
    /// Unique container name (see [`crate::naming::ResourceNaming`]).
    pub name: String,
    /// Image to run.
    pub image: ImageRef,
    /// Overrides the image command.
    pub cmd: Option<Vec<String>>,
    /// Environment, including decrypted secrets. `Debug` prints keys only.
    pub env: EnvVars,
    /// Extra labels (the managed label is always added by the adapter).
    pub labels: Labels,
    /// Networks to join, in order. The first one is the primary network.
    pub networks: Vec<NetworkAttachment>,
    /// Ports published on the host (infrastructure containers only).
    pub published_ports: Vec<PublishedPort>,
    /// Host paths mounted into the container (infrastructure containers only).
    pub mounts: Vec<BindMount>,
    /// Service volumes: named volumes (created, labeled as managed, when missing;
    /// never removed) and bind mounts of existing host paths, checked against the
    /// [`crate::BindPolicy`].
    pub volumes: Vec<Volume>,
    /// Runtime restart policy.
    pub restart_policy: RestartPolicy,
    /// Default grace period between `SIGTERM` and `SIGKILL`.
    pub stop_grace: Duration,
    /// Memory limit in bytes.
    pub memory_limit_bytes: Option<u64>,
}

impl ContainerSpec {
    /// Checks the spec is creatable.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if the name is empty, no network is attached, a
    /// network is attached twice, a mount path is relative, a volume is refused by
    /// the standard [`crate::BindPolicy`], or two mounts or volumes share a target.
    pub fn validate(&self) -> Result<(), ValidationError> {
        let err = |reason: &str| Err(ValidationError::new("container spec", &self.name, reason));
        if self.name.is_empty() {
            return err("name must not be empty");
        }
        if self.networks.is_empty() {
            return err("must join at least one network");
        }
        let mut seen = std::collections::BTreeSet::new();
        if !self.networks.iter().all(|n| seen.insert(&n.network)) {
            return err("a network is attached twice");
        }
        if self
            .mounts
            .iter()
            .any(|m| !m.source.is_absolute() || !m.target.starts_with('/'))
        {
            return err("mount paths must be absolute");
        }
        for volume in &self.volumes {
            volume.validate()?;
        }
        let mut targets = std::collections::BTreeSet::new();
        let unique = self
            .mounts
            .iter()
            .map(|m| m.target.as_str())
            .chain(self.volumes.iter().map(|v| v.target.as_str()))
            .all(|target| targets.insert(target));
        if !unique {
            return err("two mounts share a target path");
        }
        Ok(())
    }
}

/// Lifecycle state of a container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ContainerState {
    /// Created, never started.
    Created,
    /// Running.
    Running,
    /// Paused.
    Paused,
    /// Being restarted by the runtime.
    Restarting,
    /// Stopped.
    Exited,
    /// Being removed.
    Removing,
    /// Failed to stop or remove.
    Dead,
    /// Any state this version does not know.
    Unknown,
}

/// Observed state of a managed container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerInfo {
    /// Runtime id.
    pub id: ContainerId,
    /// Name, without the leading `/`.
    pub name: String,
    /// Image reference the container was created from.
    pub image: String,
    /// Lifecycle state.
    pub state: ContainerState,
    /// All labels.
    pub labels: Labels,
    /// Names of the networks the container is attached to.
    pub networks: Vec<String>,
    /// The container's address on each network it is attached to (running
    /// containers only).
    pub addresses: BTreeMap<String, IpAddr>,
    /// Exit code of the last run, if it exited.
    pub exit_code: Option<i64>,
    /// How many times the runtime restarted the container.
    pub restart_count: u64,
}

/// Which output stream a log line came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LogStream {
    /// Standard output.
    Stdout,
    /// Standard error.
    Stderr,
}

/// One chunk of container output (usually one line).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogLine {
    /// Origin stream.
    pub stream: LogStream,
    /// Content, lossily decoded as UTF-8.
    pub message: String,
    /// When the runtime recorded it, if it reports timestamps.
    pub at: Option<Timestamp>,
}

/// What logs to read.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LogOptions {
    /// Keep streaming new output.
    pub follow: bool,
    /// Only the last `n` lines of existing output.
    pub tail: Option<u32>,
    /// Only output produced after this time.
    pub since: Option<Timestamp>,
}

/// A one-shot resource usage sample of a container.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct ContainerStats {
    /// CPU usage relative to one core (`100.0` = one full core).
    pub cpu_percent: f64,
    /// Memory in use, in bytes (excluding page cache).
    pub memory_usage_bytes: u64,
    /// Memory limit, in bytes.
    pub memory_limit_bytes: u64,
    /// Bytes received, all interfaces.
    pub network_rx_bytes: u64,
    /// Bytes sent, all interfaces.
    pub network_tx_bytes: u64,
    /// Bytes read from block devices.
    pub block_read_bytes: u64,
    /// Bytes written to block devices.
    pub block_write_bytes: u64,
    /// Number of processes.
    pub pids: u64,
}

/// What happened to a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ContainerEventKind {
    /// Created.
    Create,
    /// Started.
    Start,
    /// Stopped by request.
    Stop,
    /// The main process exited.
    Die {
        /// Exit code, if reported.
        exit_code: Option<i64>,
    },
    /// Killed by the out-of-memory killer.
    Oom,
    /// Restarted.
    Restart,
    /// Removed.
    Destroy,
    /// Docker healthcheck status changed (`healthy`, `unhealthy`, ...).
    Health(String),
    /// Any other action, verbatim.
    Other(String),
}

/// A lifecycle event of a managed container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerEvent {
    /// Runtime id.
    pub container_id: ContainerId,
    /// Container name.
    pub name: String,
    /// What happened.
    pub kind: ContainerEventKind,
    /// Container labels.
    pub labels: Labels,
    /// When it happened.
    pub at: Timestamp,
}

/// Selects images to prune. A label filter is mandatory so pruning never touches
/// images Zefir does not own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImagePruneFilter {
    labels: Labels,
    dangling_only: bool,
}

impl ImagePruneFilter {
    /// Builds a filter that matches unused images carrying all of `labels`.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if `labels` is empty.
    pub fn new(labels: Labels, dangling_only: bool) -> Result<Self, ValidationError> {
        if labels.is_empty() {
            return Err(ValidationError::new(
                "image prune filter",
                "",
                "at least one label is required",
            ));
        }
        Ok(Self {
            labels,
            dangling_only,
        })
    }

    /// Labels every pruned image must carry.
    #[must_use]
    pub fn labels(&self) -> &Labels {
        &self.labels
    }

    /// Only prune untagged (dangling) images.
    #[must_use]
    pub fn dangling_only(&self) -> bool {
        self.dangling_only
    }
}

/// Result of an image prune.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PruneReport {
    /// Ids or references of the deleted images.
    pub deleted: Vec<String>,
    /// Disk space reclaimed, in bytes.
    pub reclaimed_bytes: u64,
}

/// A container runtime failure.
#[derive(Debug, Error)]
pub enum RuntimeError {
    /// The container, network or image does not exist.
    #[error("{0} not found")]
    NotFound(String),
    /// The resource exists but is not labeled as managed by Zefir.
    #[error("{0} exists but is not managed by Zefir; refusing to touch it")]
    NotManaged(String),
    /// The request conflicts with current state (name already in use, ...).
    #[error("conflict: {0}")]
    Conflict(String),
    /// The request is invalid.
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    /// The runtime could not be reached.
    #[error("container runtime unavailable: {0}")]
    Unavailable(String),
    /// Any other runtime error.
    #[error("container runtime error: {0}")]
    Other(String),
}

/// Manages containers, networks and images on one node.
// The mock stores `pull_image`'s `Option<&RegistryAuth>` argument by reference.
#[cfg_attr(feature = "mocks", allow(clippy::ref_option_ref))]
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ContainerRuntime: Send + Sync {
    /// Creates the network if missing. Succeeds if a managed network with the same
    /// name exists; fails with [`RuntimeError::NotManaged`] if an unmanaged one does,
    /// and with [`RuntimeError::Conflict`] if its `internal` flag differs.
    async fn ensure_network(&self, spec: &NetworkSpec) -> Result<(), RuntimeError>;

    /// Removes a managed network. Removing a missing network succeeds.
    async fn remove_network(&self, name: &str) -> Result<(), RuntimeError>;

    /// Returns `true` if the image is present locally.
    async fn image_exists(&self, image: &ImageRef) -> Result<bool, RuntimeError>;

    /// Pulls an image from its registry, authenticating with `auth` when
    /// given (callers pass only the credential of the image's registry; it is
    /// used for this pull and never stored).
    async fn pull_image<'a>(
        &self,
        image: &ImageRef,
        auth: Option<&'a RegistryAuth>,
    ) -> Result<(), RuntimeError>;

    /// Creates (but does not start) a container and joins all its networks.
    async fn create_container(&self, spec: &ContainerSpec) -> Result<ContainerId, RuntimeError>;

    /// Starts a managed container. Starting a running container succeeds.
    async fn start_container(&self, name: &str) -> Result<(), RuntimeError>;

    /// Stops a managed container: `SIGTERM`, then `SIGKILL` after `grace`. Stopping a
    /// stopped container succeeds.
    async fn stop_container(&self, name: &str, grace: Duration) -> Result<(), RuntimeError>;

    /// Removes a managed container (`force` kills it first if running). Removing a
    /// missing container succeeds.
    async fn remove_container(&self, name: &str, force: bool) -> Result<(), RuntimeError>;

    /// Inspects a managed container; `None` if it does not exist.
    async fn inspect_container(&self, name: &str) -> Result<Option<ContainerInfo>, RuntimeError>;

    /// Lists managed containers (running or not) carrying all of `labels`.
    async fn list_containers(&self, labels: &Labels) -> Result<Vec<ContainerInfo>, RuntimeError>;

    /// Streams the output of a managed container.
    fn logs(
        &self,
        name: &str,
        options: LogOptions,
    ) -> BoxStream<'static, Result<LogLine, RuntimeError>>;

    /// Takes a one-shot resource usage sample of a running managed container.
    async fn stats(&self, name: &str) -> Result<ContainerStats, RuntimeError>;

    /// Streams lifecycle events of managed containers that happen from the moment of
    /// the call (not of the first poll). Events from up to one second before the call
    /// may be included; consumers must tolerate duplicates.
    fn events(&self) -> BoxStream<'static, Result<ContainerEvent, RuntimeError>>;

    /// Removes unused images matching `filter`.
    async fn prune_images(&self, filter: &ImagePruneFilter) -> Result<PruneReport, RuntimeError>;

    /// Waits until a managed container stops and returns its exit code.
    async fn wait_container(&self, name: &str) -> Result<i64, RuntimeError>;

    /// The registry digest reference (`repository@sha256:…`) of a local image, if
    /// it was pulled from a registry. `None` for images that only exist locally.
    async fn image_digest(&self, image: &ImageRef) -> Result<Option<ImageRef>, RuntimeError>;

    /// Removes one image reference (a tag or a digest reference) without forcing.
    /// Returns `false` if it does not exist. If other references point to the same
    /// image, only this reference is removed; the image itself is deleted only when
    /// no container (of any owner) uses it, otherwise the call fails with
    /// [`RuntimeError::Conflict`].
    ///
    /// Callers must only pass references Zefir itself deployed: images carry no
    /// ownership label.
    async fn remove_image(&self, image: &ImageRef) -> Result<bool, RuntimeError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(networks: &[&str]) -> ContainerSpec {
        ContainerSpec {
            name: "zefir-shop--api".into(),
            image: ImageRef::new("traefik/whoami").unwrap(),
            cmd: None,
            env: EnvVars::new(),
            labels: Labels::new(),
            networks: networks
                .iter()
                .map(|n| NetworkAttachment {
                    network: (*n).into(),
                    aliases: vec![],
                })
                .collect(),
            published_ports: vec![],
            mounts: vec![],
            volumes: vec![],
            restart_policy: RestartPolicy::default(),
            stop_grace: Duration::from_secs(1),
            memory_limit_bytes: None,
        }
    }

    #[test]
    fn container_spec_needs_unique_networks() {
        assert!(spec(&["zefir-edge"]).validate().is_ok());
        assert!(spec(&[]).validate().is_err());
        assert!(spec(&["a", "a"]).validate().is_err());
    }

    #[test]
    fn container_spec_mounts_must_be_absolute() {
        let mut with_mount = spec(&["zefir-edge"]);
        with_mount.mounts = vec![BindMount {
            source: PathBuf::from("/run/zefir"),
            target: "/run/caddy".into(),
            read_only: false,
        }];
        assert!(with_mount.validate().is_ok());
        with_mount.mounts[0].source = PathBuf::from("relative");
        assert!(with_mount.validate().is_err());
    }

    #[test]
    fn container_spec_volumes_follow_the_bind_policy_and_need_distinct_targets() {
        let volume = |source: &str, target: &str| Volume {
            source: source.parse().unwrap(),
            target: target.parse().unwrap(),
            read_only: false,
        };
        let mut with_volumes = spec(&["zefir-edge"]);
        with_volumes.mounts = vec![BindMount {
            source: PathBuf::from("/run/zefir"),
            target: "/run/caddy".into(),
            read_only: false,
        }];
        with_volumes.volumes = vec![volume("data", "/data"), volume("/srv/app", "/srv")];
        assert!(with_volumes.validate().is_ok());

        with_volumes.volumes.push(volume("other", "/run/caddy"));
        assert!(with_volumes.validate().is_err(), "shares a mount's target");
        with_volumes.volumes.pop();
        with_volumes.volumes.push(volume("other", "/data"));
        assert!(with_volumes.validate().is_err(), "shares a volume's target");
        with_volumes.volumes.pop();
        with_volumes
            .volumes
            .push(volume("/var/run/docker.sock", "/sock"));
        assert!(with_volumes.validate().is_err(), "the Docker socket");
    }

    #[test]
    fn prune_filter_requires_labels() {
        assert!(ImagePruneFilter::new(Labels::new(), true).is_err());
        let labels = Labels::from([("dev.zefir.test".to_owned(), "true".to_owned())]);
        let filter = ImagePruneFilter::new(labels, false).unwrap();
        assert!(!filter.dangling_only());
        assert_eq!(filter.labels().len(), 1);
    }
}
