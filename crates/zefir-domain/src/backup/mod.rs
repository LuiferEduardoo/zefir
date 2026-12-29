//! Database backups: what to dump ([`BackupPolicy`]), when ([`BackupSchedule`]),
//! where to ([`StorageTarget`]), for how long ([`expired`]) and the jobs that
//! do it on a node ([`BackupJob`]).
//!
//! The Control Plane owns policies, destinations and the history
//! ([`BackupRecord`]); the agent of the node runs the jobs and moves the bytes
//! itself, so a dump never crosses the Control Plane.
//!
//! See `docs/backups.md`.

mod destination;
mod engine;
mod job;
mod key;
mod policy;
mod record;

pub use destination::{
    BackupDestination, DestinationRef, MAX_S3_SECRET_LEN, S3Access, S3Addressing, S3Location,
    StorageTarget, validate_s3_secret,
};
pub use engine::{DatabaseAccess, DatabaseEngine, DatabaseIdent, SuggestedAccess, suggest_access};
pub use job::{
    BackupJob, DeleteBackup, JobKind, JobPhase, JobStatus, RestoreBackup, RunBackup, SafetyBackup,
    SafetyTarget, StoredObject,
};
pub use key::{BackupKey, KeyParts, MAX_KEY_LEN, utc_stamp};
pub use policy::{
    BackupPolicy, BackupSchedule, DEFAULT_KEEP, MAX_KEEP, Weekday, expired, validate_keep,
};
#[cfg(test)]
pub(crate) use record::tests::record as test_record;
pub use record::{BackupKind, BackupRecord};

use std::time::Duration;

/// The capability an agent advertises in its `Hello` when it can run backup
/// jobs.
pub const BACKUPS_CAPABILITY: &str = "backups";

/// The longest a job may run on its node.
pub const JOB_TIME_LIMIT: Duration = Duration::from_hours(6);

/// How long the Control Plane waits for news of a job before failing it.
pub const JOB_SILENCE_LIMIT: Duration = Duration::from_hours(7);

/// How long a scheduled backup waits for an offline node before it fails.
pub const OFFLINE_NODE_WAIT: Duration = Duration::from_hours(1);
