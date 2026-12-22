//! Containers found on a Docker host that Zefir does not manage.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;
use std::num::NonZeroU16;

use crate::ports::PortProtocol;

/// Docker Compose's project label.
pub const COMPOSE_PROJECT_LABEL: &str = "com.docker.compose.project";
/// Docker Compose's service label.
pub const COMPOSE_SERVICE_LABEL: &str = "com.docker.compose.service";

/// A container as `docker inspect` describes it, reduced to what the migration
/// needs. Strings are kept as Docker reports them: the planner validates them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredContainer {
    /// The runtime's container id.
    pub id: String,
    /// The container name, without Docker's leading `/`.
    pub name: String,
    /// The image reference the container was created from (`Config.Image`): a
    /// name such as `postgres:16`, or an image id (`sha256:…`) when it was
    /// created from an untagged image.
    pub image: String,
    /// Whether the image is known to a registry: `Some(false)` when the local
    /// image has no repository digest (built on this host), `None` when unknown.
    pub image_in_registry: Option<bool>,
    /// `true` while the container is running.
    pub running: bool,
    /// The container's environment, without the variables it inherits
    /// unchanged from its image.
    pub env: DiscoveredEnv,
    /// Container ports: published on the host (`host_port` set) or only exposed.
    pub ports: Vec<DiscoveredPort>,
    /// Mounts.
    pub mounts: Vec<DiscoveredMount>,
    /// Networks joined, with the container's address and DNS names on each.
    pub networks: Vec<DiscoveredNetwork>,
    /// The network mode.
    pub network_mode: NetworkMode,
    /// `true` for a privileged container.
    pub privileged: bool,
    /// The restart policy.
    pub restart: DiscoveredRestart,
    /// The command, when it differs from the image's.
    pub command: Option<Vec<String>>,
    /// The entrypoint, when it differs from the image's.
    pub entrypoint: Option<Vec<String>>,
    /// Other non-default runtime settings Zefir does not replicate, as
    /// `setting=value` (for example `cap_add=NET_ADMIN`).
    pub extra_settings: Vec<String>,
    /// Labels.
    pub labels: BTreeMap<String, String>,
}

impl DiscoveredContainer {
    /// The Compose project the container belongs to, if any.
    #[must_use]
    pub fn compose_project(&self) -> Option<&str> {
        self.labels
            .get(COMPOSE_PROJECT_LABEL)
            .map(String::as_str)
            .filter(|p| !p.is_empty())
    }

    /// The Compose service the container runs, if any.
    #[must_use]
    pub fn compose_service(&self) -> Option<&str> {
        self.labels
            .get(COMPOSE_SERVICE_LABEL)
            .map(String::as_str)
            .filter(|s| !s.is_empty())
    }
}

/// A container's environment variables, in Docker's order. `Debug` prints the
/// keys only: values often hold credentials.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct DiscoveredEnv(Vec<(String, String)>);

impl DiscoveredEnv {
    /// An empty environment.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Parses Docker's `KEY=value` strings (a string without `=` is a key with
    /// an empty value).
    #[must_use]
    pub fn from_docker<'a>(entries: impl IntoIterator<Item = &'a str>) -> Self {
        entries
            .into_iter()
            .map(|entry| match entry.split_once('=') {
                Some((key, value)) => (key.to_owned(), value.to_owned()),
                None => (entry.to_owned(), String::new()),
            })
            .collect()
    }

    /// The variables, in order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(k, v)| (k.as_str(), v.as_str()))
    }

    /// Number of variables.
    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len()
    }

    /// `true` without variables.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

impl FromIterator<(String, String)> for DiscoveredEnv {
    fn from_iter<I: IntoIterator<Item = (String, String)>>(iter: I) -> Self {
        Self(iter.into_iter().collect())
    }
}

impl fmt::Debug for DiscoveredEnv {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(k, _)| k))
            .finish()
    }
}

/// A container port.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscoveredPort {
    /// The port inside the container.
    pub container_port: NonZeroU16,
    /// Its protocol.
    pub protocol: PortProtocol,
    /// The host interface it is published on (`None` when published on all
    /// interfaces or not published).
    pub host_ip: Option<IpAddr>,
    /// The host port it is published on; `None` when only exposed.
    pub host_port: Option<u16>,
}

/// Where a mount comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MountSource {
    /// A named (or anonymous) Docker volume.
    Volume(String),
    /// A host path.
    Bind(String),
    /// A `tmpfs` mount.
    Tmpfs,
    /// Any other kind (`npipe`, `cluster`, `image`), by name.
    Other(String),
}

/// A mount of a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredMount {
    /// What is mounted.
    pub source: MountSource,
    /// Where, inside the container.
    pub target: String,
    /// `true` when mounted read-only.
    pub read_only: bool,
}

/// A network a container joined.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredNetwork {
    /// The network name.
    pub name: String,
    /// The container's address on it.
    pub ip: Option<IpAddr>,
    /// The container's DNS names on it (aliases, Compose service name, …).
    pub aliases: Vec<String>,
}

/// A container's network mode.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum NetworkMode {
    /// Bridge or user-defined networks.
    #[default]
    Bridge,
    /// The host's network stack (`network_mode: host`).
    Host,
    /// No network.
    None,
    /// Another container's network stack (`container:<id>`).
    Container(String),
}

/// A container's restart policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DiscoveredRestart {
    /// Never restarted.
    #[default]
    No,
    /// Always restarted.
    Always,
    /// Restarted unless explicitly stopped.
    UnlessStopped,
    /// Restarted after a non-zero exit.
    OnFailure {
        /// Maximum number of restarts (`0`: unlimited).
        max_retries: u32,
    },
}
