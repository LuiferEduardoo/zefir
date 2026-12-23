//! The migration executor port: carries out a confirmed
//! [`MigrationSelection`] (deploy each selected service, hand ports 80/443
//! over from nginx to Caddy, verify, keep a backup for rollback).
//!
//! The installer (`zefir install`) builds the selection and calls this port;
//! the executor itself is implemented by milestone M6e's migration unit
//! (plan 0002, unit 27).

use std::fmt;

use async_trait::async_trait;
use thiserror::Error;

use crate::migration::MigrationSelection;

/// The migration cannot run or failed.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum MigrationError {
    /// No executor is available, or a precondition does not hold (nginx
    /// cannot be validated, the backup directory is not writable, …). Nothing
    /// was changed.
    #[error("the migration cannot run: {0}")]
    Unavailable(String),
    /// The migration started and failed; the executor restored what it had
    /// changed (the message says what, if anything, could not be restored).
    #[error("the migration failed: {0}")]
    Failed(String),
}

/// A step of a running migration, reported to the installer's progress view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationEvent {
    /// The service concerned (`<project>/<service>`), or `None` for a global
    /// step (backup, nginx reload, …).
    pub service: Option<String>,
    /// What happens, in one line. Never holds a secret value.
    pub message: String,
}

impl fmt::Display for MigrationEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.service {
            Some(service) => write!(f, "{service}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

/// Receives the [`MigrationEvent`]s of a running migration.
pub trait MigrationProgress: Send + Sync {
    /// Called for every step, in order.
    fn report(&self, event: MigrationEvent);
}

/// The result of a migration that ran.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MigrationOutcome {
    /// The services now served by Zefir (`<project>/<service>`).
    pub migrated: Vec<String>,
    /// The services that were rolled back, with the reason.
    pub rolled_back: Vec<(String, String)>,
    /// Where the backup `zefir migrate rollback` restores from.
    pub backup: Option<String>,
    /// The registries whose credentials were imported into Zefir.
    pub registries: Vec<String>,
}

/// Carries out a confirmed migration.
#[async_trait]
pub trait MigrationExecutor: Send + Sync {
    /// Checks, without changing anything, that `selection` can be migrated on
    /// this host. The installer calls it before the summary is confirmed, so
    /// an impossible migration is refused before the host changes.
    ///
    /// # Errors
    ///
    /// Returns [`MigrationError::Unavailable`] with the reason.
    async fn preflight(&self, selection: &MigrationSelection) -> Result<(), MigrationError>;

    /// Migrates the selected candidates, reporting each step to `progress`.
    /// An empty selection does nothing.
    ///
    /// # Errors
    ///
    /// Returns [`MigrationError`] when the migration could not run or failed.
    async fn migrate(
        &self,
        selection: &MigrationSelection,
        progress: &dyn MigrationProgress,
    ) -> Result<MigrationOutcome, MigrationError>;
}
