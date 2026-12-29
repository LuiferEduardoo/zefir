//! The jobs a node runs: back up, restore and delete.

use std::fmt;
use std::str::FromStr;

use super::{BackupKey, DatabaseAccess, StorageTarget};
use crate::{BackupId, ServiceId, Timestamp, ValidationError};

/// What a job does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobKind {
    /// Dumps a database.
    Backup,
    /// Loads a dump into a database.
    Restore,
}

impl JobKind {
    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Backup => "backup",
            Self::Restore => "restore",
        }
    }
}

impl FromStr for JobKind {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "backup" => Ok(Self::Backup),
            "restore" => Ok(Self::Restore),
            _ => Err(ValidationError::new(
                "backup job kind",
                s,
                "expected backup or restore",
            )),
        }
    }
}

/// Where a job is in its life. It only moves forward (see
/// [`Self::can_become`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobStatus {
    /// Accepted; waiting for the node, or for an earlier job on it.
    Queued,
    /// Running.
    Running,
    /// Finished well.
    Succeeded,
    /// Finished badly (see the job's error).
    Failed,
}

impl JobStatus {
    /// Every status.
    pub const ALL: [Self; 4] = [Self::Queued, Self::Running, Self::Succeeded, Self::Failed];

    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
        }
    }

    /// `true` once the job is over.
    #[must_use]
    pub const fn is_terminal(self) -> bool {
        matches!(self, Self::Succeeded | Self::Failed)
    }

    /// `true` when a report of `next` may replace this status. Reports are
    /// delivered at least once, so an old one must not reopen a job.
    #[must_use]
    pub const fn can_become(self, next: Self) -> bool {
        match self {
            Self::Queued => true,
            Self::Running => !matches!(next, Self::Queued),
            Self::Succeeded | Self::Failed => false,
        }
    }
}

impl fmt::Display for JobStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for JobStatus {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|status| status.as_str() == s)
            .ok_or_else(|| {
                ValidationError::new(
                    "backup job status",
                    s,
                    "expected queued, running, succeeded or failed",
                )
            })
    }
}

/// What a running job is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum JobPhase {
    /// Dumping the database to its destination.
    Dumping,
    /// Reading and checking the stored backup before touching the database.
    Verifying,
    /// Dumping the current database before replacing it.
    SafetyBackup,
    /// Loading the backup.
    Restoring,
    /// Putting the restored database in place (`PostgreSQL`).
    Swapping,
}

impl JobPhase {
    /// Every phase.
    pub const ALL: [Self; 5] = [
        Self::Dumping,
        Self::Verifying,
        Self::SafetyBackup,
        Self::Restoring,
        Self::Swapping,
    ];

    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dumping => "dumping",
            Self::Verifying => "verifying",
            Self::SafetyBackup => "safety_backup",
            Self::Restoring => "restoring",
            Self::Swapping => "swapping",
        }
    }
}

impl fmt::Display for JobPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for JobPhase {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|phase| phase.as_str() == s)
            .ok_or_else(|| ValidationError::new("backup job phase", s, "unknown phase"))
    }
}

/// A complete backup in its destination.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredObject {
    /// Its name.
    pub key: BackupKey,
    /// The size of the stored (compressed) bytes.
    pub size: u64,
    /// The lowercase hexadecimal SHA-256 of the stored bytes.
    pub sha256: String,
}

impl StoredObject {
    /// Checks the size and the digest.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] for an empty object or a digest that is
    /// not 64 lowercase hexadecimal digits.
    pub fn validate(&self) -> Result<(), ValidationError> {
        if self.size == 0 {
            return Err(ValidationError::new("backup size", "0", "must not be zero"));
        }
        let hex = self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        if !hex {
            return Err(ValidationError::new(
                "backup digest",
                self.sha256.chars().take(80).collect::<String>(),
                "must be 64 lowercase hexadecimal digits",
            ));
        }
        Ok(())
    }
}

/// Back up one database of a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunBackup {
    /// The job; sending it twice starts one job.
    pub id: BackupId,
    /// The database.
    pub access: DatabaseAccess,
    /// The name of the backup to store.
    pub key: BackupKey,
    /// Where to store it.
    pub target: StorageTarget,
    /// The size of the last good backup of the same database, used to check
    /// the free disk space.
    pub previous_size: Option<u64>,
}

/// The backup of the current database made before a restore.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafetyTarget {
    /// Its id in the history.
    pub id: BackupId,
    /// Its name in the destination of the restored backup.
    pub key: BackupKey,
}

/// Restore a stored backup into a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreBackup {
    /// The job; sending it twice starts one job.
    pub id: BackupId,
    /// The database to replace, and as whom.
    pub access: DatabaseAccess,
    /// The backup to restore.
    pub object: StoredObject,
    /// Where it is stored.
    pub source: StorageTarget,
    /// The safety backup to make first; `None` when the user declined it.
    pub safety: Option<SafetyTarget>,
}

/// Delete one stored backup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeleteBackup {
    /// Its name.
    pub key: BackupKey,
    /// Where it is stored.
    pub target: StorageTarget,
}

/// The safety backup a restore made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SafetyBackup {
    /// Its id in the history.
    pub id: BackupId,
    /// The stored dump.
    pub object: StoredObject,
}

/// The state of a job, reported on every change. The Control Plane upserts
/// reports, so duplicates are harmless.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupJob {
    /// The job.
    pub id: BackupId,
    /// The service whose database is dumped or replaced.
    pub service_id: ServiceId,
    /// What it does.
    pub kind: JobKind,
    /// Where it is.
    pub status: JobStatus,
    /// What it is doing, while running; the last thing it did, once over.
    pub phase: Option<JobPhase>,
    /// The stored dump of a finished backup.
    pub object: Option<StoredObject>,
    /// The safety backup a restore made (also when the restore then failed).
    pub safety: Option<SafetyBackup>,
    /// Why it failed (secrets redacted).
    pub error: Option<String>,
    /// When the node accepted it.
    pub created_at: Timestamp,
    /// When it started running.
    pub started_at: Option<Timestamp>,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
}

impl BackupJob {
    /// A job the node just accepted.
    #[must_use]
    pub const fn queued(
        id: BackupId,
        service_id: ServiceId,
        kind: JobKind,
        created_at: Timestamp,
    ) -> Self {
        Self {
            id,
            service_id,
            kind,
            status: JobStatus::Queued,
            phase: None,
            object: None,
            safety: None,
            error: None,
            created_at,
            started_at: None,
            finished_at: None,
        }
    }

    /// Moves to `phase`; the first one starts the job.
    pub fn enter(&mut self, phase: JobPhase, now: Timestamp) {
        self.status = JobStatus::Running;
        self.phase = Some(phase);
        self.started_at.get_or_insert(now);
    }

    /// Ends the job well.
    pub fn succeed(&mut self, now: Timestamp) {
        self.status = JobStatus::Succeeded;
        self.finished_at = Some(now);
    }

    /// Ends the job badly.
    pub fn fail(&mut self, error: impl Into<String>, now: Timestamp) {
        self.status = JobStatus::Failed;
        self.error = Some(error.into());
        self.finished_at = Some(now);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_forms_round_trip() {
        for status in JobStatus::ALL {
            assert_eq!(status.to_string().parse::<JobStatus>().unwrap(), status);
        }
        for phase in JobPhase::ALL {
            assert_eq!(phase.to_string().parse::<JobPhase>().unwrap(), phase);
        }
        for kind in [JobKind::Backup, JobKind::Restore] {
            assert_eq!(kind.as_str().parse::<JobKind>().unwrap(), kind);
        }
        assert!("done".parse::<JobStatus>().is_err());
        assert!("done".parse::<JobPhase>().is_err());
        assert!("done".parse::<JobKind>().is_err());
    }

    #[test]
    fn a_late_report_never_reopens_a_job() {
        use JobStatus::{Failed, Queued, Running, Succeeded};
        for (from, to, allowed) in [
            (Queued, Queued, true),
            (Queued, Running, true),
            (Queued, Failed, true),
            (Running, Queued, false),
            (Running, Running, true),
            (Running, Succeeded, true),
            (Succeeded, Running, false),
            (Succeeded, Failed, false),
            (Failed, Succeeded, false),
        ] {
            assert_eq!(from.can_become(to), allowed, "{from} -> {to}");
        }
    }

    #[test]
    fn jobs_record_their_times() {
        let at = Timestamp::from_millis;
        let mut job = BackupJob::queued(
            BackupId::generate(),
            ServiceId::generate(),
            JobKind::Restore,
            at(1),
        );
        job.enter(JobPhase::Verifying, at(2));
        job.enter(JobPhase::Restoring, at(3));
        assert_eq!(job.started_at, Some(at(2)));
        assert_eq!(job.phase, Some(JobPhase::Restoring));
        let mut failed = job.clone();
        failed.fail("no space", at(4));
        assert!(failed.status.is_terminal());
        assert_eq!(failed.error.as_deref(), Some("no space"));
        job.succeed(at(5));
        assert_eq!(job.finished_at, Some(at(5)));
        assert_eq!(job.error, None);
    }

    #[test]
    fn stored_objects_are_checked() {
        let object = StoredObject {
            key: BackupKey::new("a/b").unwrap(),
            size: 1,
            sha256: "0f".repeat(32),
        };
        assert!(object.validate().is_ok());
        assert!(
            StoredObject {
                size: 0,
                ..object.clone()
            }
            .validate()
            .is_err()
        );
        for bad in ["", "0F", &"0F".repeat(32), &"g0".repeat(32)] {
            let object = StoredObject {
                sha256: bad.to_owned(),
                ..object.clone()
            };
            assert!(object.validate().is_err(), "{bad}");
        }
    }
}
