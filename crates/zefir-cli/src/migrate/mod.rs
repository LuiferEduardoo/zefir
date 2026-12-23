//! The migration from Docker + nginx (plan 0002, M6e): the
//! [`zefir_domain::ports::MigrationExecutor`] `zefir install` hands a
//! confirmed [`zefir_domain::migration::MigrationSelection`] to, and the
//! `zefir migrate rollback` / `zefir migrate finalize` commands.
//!
//! - [`executor`]: backup, port hand-over, then each service (import, deploy,
//!   route, stop the old container, disable its nginx sites, verify), with a
//!   per-service restore on failure.
//! - [`rollback`]: undoing a migration from its backup, and finalizing one.
//! - [`sites`]: the nginx side, pure (which site becomes what, the files'
//!   new text through [`zefir_adapters::discovery::nginx::rewrite`]).
//! - [`manifest`]: the record kept next to the backup.
//! - [`ports`]: what the executor works through; [`system`] and [`api`]
//!   implement it on a real host and Control Plane.
//!
//! See `docs/migration.md`.

pub mod api;
pub mod executor;
pub mod manifest;
pub mod ports;
pub mod registries;
pub mod rollback;
pub mod sites;
pub mod system;

#[cfg(test)]
mod tests;

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use zefir_adapters::clock::SystemClock;
use zefir_domain::migration::MigrationSelection;
use zefir_domain::ports::{MigrationError, MigrationExecutor, MigrationOutcome, MigrationProgress};

pub use executor::{Executor, Ports, import_spec};

use crate::install::options::Mode;
use crate::install::paths;
use api::{ApiConfig, HttpControlPlane};
use ports::StepError;
use system::{DirBackups, SystemContainers, SystemEdge, SystemNginx};

/// How the migration reaches the Control Plane and this host.
#[derive(Debug, Clone)]
pub struct HostSettings {
    /// all-in-one or agent.
    pub mode: Mode,
    /// The data directory (backups, the API token).
    pub data_dir: std::path::PathBuf,
    /// The ACME email Caddy is configured with.
    pub acme_email: Option<String>,
    /// The Control Plane's API URL (agent mode).
    pub url: Option<String>,
    /// An admin API token (agent mode).
    pub token: Option<String>,
    /// Restart Zefir's service once Caddy runs (an installation; not a
    /// rollback).
    pub restart_service: bool,
}

/// The ports of this host.
///
/// # Errors
///
/// Returns why Docker cannot be reached.
pub fn system_ports(settings: &HostSettings) -> Result<Ports, StepError> {
    let unit = settings
        .restart_service
        .then(|| paths::service(settings.mode).to_owned());
    Ok(Ports {
        containers: Arc::new(SystemContainers::connect()?),
        nginx: Arc::new(SystemNginx::connect(paths::EDGE_NETWORK)?),
        edge: Arc::new(SystemEdge::connect(settings.acme_email.clone(), unit)?),
        api: Arc::new(HttpControlPlane::new(ApiConfig {
            mode: settings.mode,
            data_dir: settings.data_dir.clone(),
            url: settings.url.clone(),
            token: settings.token.clone(),
            agent_config: Path::new(paths::AGENT_CONFIG).to_owned(),
        })),
        logins: Arc::new(registries::DockerConfigFile::root()),
        backups: Arc::new(DirBackups::in_data_dir(&settings.data_dir)),
        clock: Arc::new(SystemClock),
    })
}

/// The executor of this host, or one refusing every migration with the
/// reason it cannot run (Docker unreachable).
#[must_use]
pub fn system_executor(settings: &HostSettings) -> Arc<dyn MigrationExecutor> {
    match system_ports(settings) {
        Ok(ports) => Arc::new(Executor::new(ports)),
        Err(e) => Arc::new(Unavailable(e.to_string())),
    }
}

/// Refuses every non-empty migration with its reason.
#[derive(Debug, Clone)]
pub struct Unavailable(pub String);

#[async_trait]
impl MigrationExecutor for Unavailable {
    async fn preflight(&self, selection: &MigrationSelection) -> Result<(), MigrationError> {
        if selection.is_empty() {
            Ok(())
        } else {
            Err(MigrationError::Unavailable(self.0.clone()))
        }
    }

    async fn migrate(
        &self,
        selection: &MigrationSelection,
        _progress: &dyn MigrationProgress,
    ) -> Result<MigrationOutcome, MigrationError> {
        self.preflight(selection).await?;
        Ok(MigrationOutcome::default())
    }
}
