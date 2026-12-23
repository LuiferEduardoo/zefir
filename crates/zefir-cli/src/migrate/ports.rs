//! What the migration executor needs from the host and the Control Plane.
//! [`super::system`] implements these ports on a real host, [`super::api`]
//! the Control Plane over its HTTP API; tests use fakes.

use std::path::{Path, PathBuf};

use async_trait::async_trait;
use zefir_domain::migration::NginxHost;
use zefir_domain::{
    EnvKey, Exposure, Hostname, ProjectName, RegistryAuth, RegistryHost, ServiceName, Volume,
};

/// A step failed; the message says which and why (never a secret value).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct StepError(pub String);

impl StepError {
    /// A step error with `message`.
    pub fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl From<zefir_adapters::migration::HostError> for StepError {
    fn from(err: zefir_adapters::migration::HostError) -> Self {
        Self(err.0)
    }
}

/// What a container looks like before the migration touches it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerState {
    /// It runs.
    pub running: bool,
    /// Its restart policy (`no`, `always`, `unless-stopped`, `on-failure`).
    pub restart_policy: String,
    /// Host ports it publishes.
    pub published_ports: Vec<u16>,
    /// `docker inspect` as JSON, kept in the backup.
    pub inspect: String,
}

/// Docker operations on the containers being migrated (and nginx's). The
/// executor only ever names containers the operator selected, nginx's, and
/// Zefir's Caddy.
#[async_trait]
pub trait Containers: Send + Sync {
    /// Inspects `name`; `None` when it does not exist.
    async fn inspect(&self, name: &str) -> Result<Option<ContainerState>, StepError>;
    /// Stops `name` gracefully.
    async fn stop(&self, name: &str) -> Result<(), StepError>;
    /// Starts `name`.
    async fn start(&self, name: &str) -> Result<(), StepError>;
    /// Removes the stopped container `name`, never its volumes.
    async fn remove(&self, name: &str) -> Result<(), StepError>;
    /// Sets the restart policy of `name`.
    async fn set_restart_policy(&self, name: &str, policy: &str) -> Result<(), StepError>;
}

/// Where Caddy reaches nginx once nginx moved off ports 80 and 443.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rebind {
    /// The address nginx's `listen` directives get (`address:port` or
    /// `port`).
    pub listen: String,
    /// The address Caddy dials (`address:port`).
    pub dial: String,
    /// nginx's container joined the edge network for it (and leaves it when
    /// the rebind is undone).
    pub joined: bool,
}

/// nginx's files and process, on the host or in its container.
#[async_trait]
pub trait NginxControl: Send + Sync {
    /// `nginx -T`: the configuration as nginx sees it.
    async fn dump(&self) -> Result<String, StepError>;
    /// Reads one of its files.
    async fn read(&self, path: &str) -> Result<String, StepError>;
    /// Replaces the contents of one of its files.
    async fn write(&self, path: &str, contents: &str) -> Result<(), StepError>;
    /// `nginx -t`.
    async fn test(&self) -> Result<(), StepError>;
    /// Reloads the configuration.
    async fn reload(&self) -> Result<(), StepError>;
    /// Stops nginx and keeps it from starting again (the host's unit is
    /// disabled; a container's restart policy becomes `no`). Returns what
    /// [`Self::start`] needs to undo it (a container's restart policy).
    async fn stop(&self) -> Result<Option<String>, StepError>;
    /// Undoes [`Self::stop`], given what it returned.
    async fn start(&self, restore: Option<&str>) -> Result<(), StepError>;
    /// Returns `true` when nginx holds ports 80/443 in a way a configuration
    /// change cannot release (a container publishing them): it must stop
    /// before Caddy starts.
    async fn publishes_web_ports(&self) -> Result<bool, StepError>;
    /// Prepares nginx to serve on `port` where Caddy reaches it (the host:
    /// the edge network's gateway, started after Docker; a container: joins
    /// the edge network).
    async fn prepare_rebind(&self, port: u16) -> Result<Rebind, StepError>;
    /// Undoes [`Self::prepare_rebind`], given what it returned.
    async fn undo_rebind(&self, rebind: &Rebind) -> Result<(), StepError>;
}

/// Builds the [`NginxControl`] of where nginx runs.
pub trait NginxLocator: Send + Sync {
    /// The control of nginx at `host`.
    fn locate(&self, host: &NginxHost) -> Box<dyn NginxControl>;
}

/// Zefir's Caddy edge.
#[async_trait]
pub trait Edge: Send + Sync {
    /// Starts Caddy on ports 80/443 (creating its container when missing),
    /// loads Zefir's server configuration and restarts Zefir's service so it
    /// connects to it. Returns `true` when Caddy was not running before.
    async fn start(&self) -> Result<bool, StepError>;
    /// Stops Caddy and keeps it stopped (a rollback hands 80/443 back).
    async fn stop(&self) -> Result<(), StepError>;
    /// Forwards `hosts` to `dial` (nginx); no hosts removes the route.
    async fn set_fallback(&self, hosts: &[Hostname], dial: &str) -> Result<(), StepError>;
    /// Removes the route of [`Self::set_fallback`].
    async fn remove_fallback(&self) -> Result<(), StepError>;
    /// Returns `true` when a Zefir route proxies `host`.
    async fn serves(&self, host: &Hostname) -> Result<bool, StepError>;
}

/// A service to create in Zefir, from a migration candidate.
#[derive(Clone, PartialEq, Eq)]
pub struct ImportSpec {
    /// Its project.
    pub project: ProjectName,
    /// Its name.
    pub service: ServiceName,
    /// The image.
    pub image: String,
    /// Public on a port, or internal.
    pub exposure: Exposure,
    /// Plain variables.
    pub env: Vec<(EnvKey, String)>,
    /// Secrets (sealed by the Control Plane).
    pub secrets: Vec<(EnvKey, String)>,
    /// Volumes, reused in place.
    pub volumes: Vec<Volume>,
    /// `stop-first` instead of blue-green.
    pub stop_first: bool,
    /// Domains, routed once the service runs.
    pub domains: Vec<Hostname>,
}

impl std::fmt::Debug for ImportSpec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImportSpec")
            .field("project", &self.project)
            .field("service", &self.service)
            .field("image", &self.image)
            .field("env", &self.env.iter().map(|(k, _)| k).collect::<Vec<_>>())
            .field(
                "secrets",
                &self.secrets.iter().map(|(k, _)| k).collect::<Vec<_>>(),
            )
            .field("domains", &self.domains)
            .finish_non_exhaustive()
    }
}

impl ImportSpec {
    /// `<project>/<service>`.
    #[must_use]
    pub fn name(&self) -> String {
        format!("{}/{}", self.project, self.service)
    }
}

/// The Control Plane, through its API.
#[async_trait]
pub trait ControlPlane: Send + Sync {
    /// Checks, without changing anything, that the Control Plane can be
    /// reached once installed (an agent needs its URL and an admin token).
    async fn check(&self) -> Result<(), StepError>;
    /// Waits until the API answers and an admin token works.
    async fn connect(&self) -> Result<(), StepError>;
    /// Creates the project unless it exists.
    async fn ensure_project(&self, project: &ProjectName) -> Result<(), StepError>;
    /// Creates the service **without its domains**; an existing service is an
    /// error (it is never overwritten).
    async fn create_service(&self, spec: &ImportSpec) -> Result<(), StepError>;
    /// Sets the service's secrets.
    async fn set_secrets(&self, spec: &ImportSpec) -> Result<(), StepError>;
    /// Deploys the service and waits until the deployment ends.
    async fn deploy(&self, spec: &ImportSpec) -> Result<(), StepError>;
    /// Gives the service its domains (Caddy routes them to it).
    async fn route_domains(&self, spec: &ImportSpec) -> Result<(), StepError>;
    /// Returns `true` when every node it is placed on runs it.
    async fn runs(&self, project: &ProjectName, service: &ServiceName) -> Result<bool, StepError>;
    /// The registries Zefir has a credential for.
    async fn registry_hosts(&self) -> Result<Vec<RegistryHost>, StepError>;
    /// Stores a registry credential (`zefir registries add`).
    async fn add_registry(&self, auth: &RegistryAuth) -> Result<(), StepError>;
    /// Deletes the service (its containers and routes; never its volumes).
    async fn delete_service(
        &self,
        project: &ProjectName,
        service: &ServiceName,
    ) -> Result<(), StepError>;
}

/// The backup directories under `<data_dir>/migration/`.
pub trait Backups: Send + Sync {
    /// Creates the directory `name` and returns it.
    ///
    /// # Errors
    ///
    /// Returns why it cannot be created.
    fn create(&self, name: &str) -> Result<PathBuf, StepError>;
    /// Writes `file` (a relative path) in `dir`, mode `0600`.
    ///
    /// # Errors
    ///
    /// Returns why it cannot be written.
    fn write(&self, dir: &Path, file: &str, contents: &[u8]) -> Result<(), StepError>;
    /// Reads `file` in `dir`.
    ///
    /// # Errors
    ///
    /// Returns why it cannot be read.
    fn read(&self, dir: &Path, file: &str) -> Result<Vec<u8>, StepError>;
    /// The most recent backup directory, if any.
    ///
    /// # Errors
    ///
    /// Returns why the directory cannot be listed.
    fn latest(&self) -> Result<Option<PathBuf>, StepError>;
    /// Checks, without changing anything, that backups can be written.
    ///
    /// # Errors
    ///
    /// Returns why not.
    fn check(&self) -> Result<(), StepError>;
}
