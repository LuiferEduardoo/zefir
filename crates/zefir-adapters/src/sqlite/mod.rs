//! SQLite persistence (sqlx): connection setup, migrations and repositories.
//!
//! Two independent schemas exist, one per role:
//!
//! - [`Schema::Control`] (`cp.db`): the Control Plane's intent and history.
//! - [`Schema::Agent`] (`agent.db`): a node's local copy of desired state (secrets
//!   sealed with the node key), outbox, applied commands, deployment history,
//!   identity, rollups and Priority Shedding state, so the agent keeps working
//!   without the Control Plane. Its `deployments`, `deployment_events` and
//!   `releases` tables mirror `cp.db`'s columns without foreign keys, so
//!   [`SqliteDeploymentRepository`] and [`SqliteReleaseRepository`] work against
//!   either database.
//!
//! Every connection enables WAL journaling (file databases), foreign keys,
//! `synchronous = NORMAL` and a busy timeout.

use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use sqlx::migrate::Migrator;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use thiserror::Error;

mod alerts;
mod auth;
mod backup_jobs;
mod backups;
mod deploys;
mod desired;
mod enroll;
mod github;
mod identity;
mod instances;
mod nodes;
mod outbox;
#[cfg(feature = "pki")]
mod pki;
mod registries;
mod repositories;
mod rollups;
mod rows;
mod secrets;
mod shedding;
mod updates;
mod users;
mod volumes;

pub use alerts::{SqliteAlertChannelRepository, SqliteAlertRepository};
pub use auth::{SqliteApiTokenRepository, SqliteWebhookRepository};
pub use backup_jobs::SqliteBackupJobRepository;
pub use backups::{
    SqliteBackupDestinationRepository, SqliteBackupPolicyRepository, SqliteBackupRepository,
};
pub use deploys::{SqliteDeploymentRepository, SqliteReleaseRepository};
pub use desired::SqliteDesiredStateRepository;
pub use enroll::SqliteEnrollTokenRepository;
pub use github::{SqliteBuildRepository, SqliteGitSourceRepository, SqliteGithubRepository};
pub use identity::{AgentIdentity, SqliteIdentityStore};
pub use instances::SqliteInstanceRepository;
pub use nodes::SqliteNodeRepository;
pub use outbox::{SqliteAppliedCommandRepository, SqliteOutboxRepository};
#[cfg(feature = "pki")]
pub use pki::{PkiStoreError, SqlitePkiStore};
pub use registries::SqliteRegistryCredentialRepository;
pub use repositories::{SqliteDomainRepository, SqliteProjectRepository, SqliteServiceRepository};
pub use rollups::SqliteMetricRollupRepository;
pub use secrets::SqliteSecretRepository;
pub use shedding::SqliteShedStateRepository;
/// The connection pool type returned by [`open`] and [`open_in_memory`].
pub use sqlx::sqlite::SqlitePool;
pub use updates::SqliteUpdateRepository;
pub use users::{SqliteAuditRepository, SqliteSessionRepository, SqliteUserRepository};

static CONTROL_MIGRATIONS: Migrator = sqlx::migrate!("./migrations/control");
static AGENT_MIGRATIONS: Migrator = sqlx::migrate!("./migrations/agent");

/// How long a connection waits on a locked database before failing.
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Which database schema to open.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Schema {
    /// The Control Plane database (`cp.db`).
    Control,
    /// The agent database (`agent.db`).
    Agent,
}

impl Schema {
    fn migrator(self) -> &'static Migrator {
        match self {
            Self::Control => &CONTROL_MIGRATIONS,
            Self::Agent => &AGENT_MIGRATIONS,
        }
    }
}

/// Failure to open or migrate a database.
#[derive(Debug, Error)]
pub enum DatabaseError {
    /// Connecting or configuring the connection failed.
    #[error("failed to open SQLite database: {0}")]
    Connect(#[from] sqlx::Error),
    /// Applying migrations failed.
    #[error("failed to migrate SQLite database: {0}")]
    Migrate(#[from] sqlx::migrate::MigrateError),
}

/// Opens (creating if needed) a file database and applies pending migrations.
///
/// # Errors
///
/// Returns a [`DatabaseError`] if the file cannot be opened or a migration fails.
pub async fn open(
    path: &Path,
    schema: Schema,
    max_connections: u32,
) -> Result<SqlitePool, DatabaseError> {
    let options = base_options(SqliteConnectOptions::new().filename(path))
        .create_if_missing(true)
        .journal_mode(SqliteJournalMode::Wal);
    let pool = SqlitePoolOptions::new()
        .max_connections(max_connections.max(1))
        .connect_with(options)
        .await?;
    schema.migrator().run(&pool).await?;
    Ok(pool)
}

/// Opens a fresh, migrated in-memory database (tests and ephemeral use).
///
/// The pool holds a single connection that is never recycled, because every SQLite
/// in-memory connection is a separate database.
///
/// # Errors
///
/// Returns a [`DatabaseError`] if a migration fails.
pub async fn open_in_memory(schema: Schema) -> Result<SqlitePool, DatabaseError> {
    let options = base_options(SqliteConnectOptions::from_str("sqlite::memory:")?);
    let pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(options)
        .await?;
    schema.migrator().run(&pool).await?;
    Ok(pool)
}

fn base_options(options: SqliteConnectOptions) -> SqliteConnectOptions {
    options
        .foreign_keys(true)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(BUSY_TIMEOUT)
}
