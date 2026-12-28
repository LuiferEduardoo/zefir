//! The history of backups and restores kept by the Control Plane.

use std::fmt;
use std::str::FromStr;

use super::{
    BackupJob, BackupKey, DatabaseAccess, DestinationRef, JOB_SILENCE_LIMIT, JobKind, JobPhase,
    JobStatus, OFFLINE_NODE_WAIT, StoredObject,
};
use crate::{
    BackupId, BackupPolicyId, NodeId, ProjectName, ServiceId, ServiceName, Timestamp,
    ValidationError,
};

/// Why a record exists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BackupKind {
    /// A backup made by the schedule; retention applies.
    Scheduled,
    /// A backup a user asked for; kept until deleted.
    Manual,
    /// The safety backup made before a restore; kept until deleted.
    PreRestore,
    /// A restore: it stores nothing.
    Restore,
}

impl BackupKind {
    /// Every kind.
    pub const ALL: [Self; 4] = [
        Self::Scheduled,
        Self::Manual,
        Self::PreRestore,
        Self::Restore,
    ];

    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Scheduled => "scheduled",
            Self::Manual => "manual",
            Self::PreRestore => "pre_restore",
            Self::Restore => "restore",
        }
    }

    /// The job that produces it.
    #[must_use]
    pub const fn job(self) -> JobKind {
        match self {
            Self::Scheduled | Self::Manual | Self::PreRestore => JobKind::Backup,
            Self::Restore => JobKind::Restore,
        }
    }
}

impl fmt::Display for BackupKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for BackupKind {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|kind| kind.as_str() == s)
            .ok_or_else(|| ValidationError::new("backup kind", s, "unknown kind"))
    }
}

/// One backup or restore, from the moment it is wanted.
///
/// It names its project and service instead of referencing them, so it
/// outlives them: the data of a deleted service can still be restored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupRecord {
    /// Identifier; also the id of the job on the node.
    pub id: BackupId,
    /// Why it exists.
    pub kind: BackupKind,
    /// The policy that made it (it may be gone).
    pub policy_id: Option<BackupPolicyId>,
    /// The service (it may be gone). For a restore, the one restored into.
    pub service_id: ServiceId,
    /// The project's name at that time.
    pub project: ProjectName,
    /// The service's name at that time.
    pub service: ServiceName,
    /// The node that runs the job, and holds a local backup.
    pub node_id: NodeId,
    /// The database.
    pub access: DatabaseAccess,
    /// Where it is stored.
    pub destination: DestinationRef,
    /// The object's name; for a restore, the name of the restored one.
    pub key: BackupKey,
    /// Where the job is.
    pub status: JobStatus,
    /// What the job is doing.
    pub phase: Option<JobPhase>,
    /// The size of the stored bytes, once done.
    pub size: Option<u64>,
    /// The SHA-256 of the stored bytes, once done.
    pub sha256: Option<String>,
    /// Why it failed.
    pub error: Option<String>,
    /// For a restore, the backup it restores; for a pre-restore backup, the
    /// restore that made it.
    pub source_id: Option<BackupId>,
    /// Who asked for it; `None` for the schedule.
    pub requested_by: Option<String>,
    /// When it was wanted.
    pub created_at: Timestamp,
    /// When the node accepted the job.
    pub dispatched_at: Option<Timestamp>,
    /// When the job started.
    pub started_at: Option<Timestamp>,
    /// When it ended.
    pub finished_at: Option<Timestamp>,
    /// When its deletion was asked for (it stays listed until it is done).
    pub delete_requested_at: Option<Timestamp>,
    /// Why the last attempt to delete it failed.
    pub delete_error: Option<String>,
}

/// Why the Control Plane gives up on a job.
const LOST: &str = "the node sent no news of this job for 7 hours";
const OFFLINE: &str = "the node was offline for an hour, so this backup was skipped";

impl BackupRecord {
    /// The stored dump, for a successful backup.
    #[must_use]
    pub fn object(&self) -> Option<StoredObject> {
        if self.kind == BackupKind::Restore || self.status != JobStatus::Succeeded {
            return None;
        }
        Some(StoredObject {
            key: self.key.clone(),
            size: self.size?,
            sha256: self.sha256.clone()?,
        })
    }

    /// `true` when it can be restored: a complete backup nobody is deleting.
    #[must_use]
    pub fn is_restorable(&self) -> bool {
        self.delete_requested_at.is_none() && self.object().is_some()
    }

    /// `true` when the Control Plane failed the job itself, without knowing
    /// how it ended.
    fn was_given_up(&self) -> bool {
        self.status == JobStatus::Failed && matches!(self.error.as_deref(), Some(LOST | OFFLINE))
    }

    /// Takes over a report of the node. Returns `false`, changing nothing,
    /// when the report is older than what is recorded. The outcome of a job
    /// that was given up (see [`Self::overdue`]) still counts: the backup may
    /// exist after all.
    pub fn apply(&mut self, job: &BackupJob) -> bool {
        let news =
            self.status.can_become(job.status) || (self.was_given_up() && job.status.is_terminal());
        if job.id != self.id || !news {
            return false;
        }
        self.status = job.status;
        self.phase = job.phase;
        self.error.clone_from(&job.error);
        self.started_at = job.started_at;
        self.finished_at = job.finished_at;
        if self.kind != BackupKind::Restore
            && let Some(object) = &job.object
        {
            self.key = object.key.clone();
            self.size = Some(object.size);
            self.sha256 = Some(object.sha256.clone());
        }
        true
    }

    /// The record of the safety backup a restore reported.
    #[must_use]
    pub fn safety_record(&self, job: &BackupJob) -> Option<Self> {
        let safety = job.safety.as_ref()?;
        Some(Self {
            id: safety.id,
            kind: BackupKind::PreRestore,
            policy_id: None,
            key: safety.object.key.clone(),
            status: JobStatus::Succeeded,
            phase: None,
            size: Some(safety.object.size),
            sha256: Some(safety.object.sha256.clone()),
            error: None,
            source_id: Some(self.id),
            started_at: job.started_at,
            finished_at: job.finished_at.or(job.started_at),
            delete_requested_at: None,
            delete_error: None,
            ..self.clone()
        })
    }

    /// Fails the job.
    pub fn fail(&mut self, error: impl Into<String>, now: Timestamp) {
        self.status = JobStatus::Failed;
        self.error = Some(error.into());
        self.finished_at = Some(now);
    }

    /// Why this job must be given up at `now`, if it must: never accepted by
    /// its node within [`OFFLINE_NODE_WAIT`], or accepted and silent for
    /// [`JOB_SILENCE_LIMIT`].
    #[must_use]
    pub fn overdue(&self, last_report: Timestamp, now: Timestamp) -> Option<&'static str> {
        if self.status.is_terminal() {
            return None;
        }
        if self.dispatched_at.is_none() {
            return (now.duration_since(self.created_at) >= OFFLINE_NODE_WAIT).then_some(OFFLINE);
        }
        (now.duration_since(last_report) >= JOB_SILENCE_LIMIT).then_some(LOST)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::time::Duration;

    use super::super::{BackupPolicy, DatabaseEngine, DatabaseIdent, SafetyBackup};
    use super::*;
    use crate::EnvKey;

    fn access() -> DatabaseAccess {
        DatabaseAccess {
            engine: DatabaseEngine::Postgres,
            database: Some(DatabaseIdent::new("app").unwrap()),
            username: DatabaseIdent::new("app").unwrap(),
            password_key: EnvKey::new("POSTGRES_PASSWORD").unwrap(),
        }
    }

    pub(crate) fn policy(schedule: &str, keep: u16) -> BackupPolicy {
        BackupPolicy {
            id: BackupPolicyId::generate(),
            service_id: ServiceId::generate(),
            access: access(),
            destination: DestinationRef::Local,
            schedule: schedule.parse().unwrap(),
            keep,
            next_run_at: None,
            created_at: Timestamp::EPOCH,
            updated_at: Timestamp::EPOCH,
        }
    }

    pub(crate) fn record(kind: BackupKind, status: JobStatus) -> BackupRecord {
        BackupRecord {
            id: BackupId::generate(),
            kind,
            policy_id: None,
            service_id: ServiceId::generate(),
            project: ProjectName::new("shop").unwrap(),
            service: ServiceName::new("db").unwrap(),
            node_id: NodeId::generate(),
            access: access(),
            destination: DestinationRef::Local,
            key: BackupKey::new("shop/db/app/x.gz").unwrap(),
            status,
            phase: None,
            size: (status == JobStatus::Succeeded).then_some(10),
            sha256: (status == JobStatus::Succeeded).then(|| "0a".repeat(32)),
            error: None,
            source_id: None,
            requested_by: None,
            created_at: Timestamp::EPOCH,
            dispatched_at: None,
            started_at: None,
            finished_at: None,
            delete_requested_at: None,
            delete_error: None,
        }
    }

    fn job(record: &BackupRecord) -> BackupJob {
        BackupJob::queued(
            record.id,
            record.service_id,
            record.kind.job(),
            Timestamp::EPOCH,
        )
    }

    #[test]
    fn kinds_round_trip() {
        for kind in BackupKind::ALL {
            assert_eq!(kind.to_string().parse::<BackupKind>().unwrap(), kind);
        }
        assert!("x".parse::<BackupKind>().is_err());
    }

    #[test]
    fn reports_move_a_record_forward_only() {
        let mut record = record(BackupKind::Manual, JobStatus::Queued);
        let mut running = job(&record);
        running.enter(JobPhase::Dumping, Timestamp::from_millis(1));
        assert!(record.apply(&running));
        assert_eq!(record.phase, Some(JobPhase::Dumping));
        assert_eq!(record.object(), None);

        let mut done = running.clone();
        done.object = Some(StoredObject {
            key: record.key.clone(),
            size: 7,
            sha256: "0b".repeat(32),
        });
        done.succeed(Timestamp::from_millis(2));
        assert!(record.apply(&done));
        assert_eq!(record.object(), done.object);
        assert!(record.is_restorable());

        // Late duplicates and reports of other jobs change nothing.
        let before = record.clone();
        assert!(!record.apply(&running));
        assert!(!record.apply(&BackupJob {
            id: BackupId::generate(),
            ..running
        }));
        assert_eq!(record, before);

        record.delete_requested_at = Some(Timestamp::EPOCH);
        assert!(!record.is_restorable());
    }

    #[test]
    fn a_restore_records_its_safety_backup_even_when_it_fails() {
        let mut restore = record(BackupKind::Restore, JobStatus::Queued);
        restore.requested_by = Some("admin".into());
        let mut report = job(&restore);
        report.enter(JobPhase::SafetyBackup, Timestamp::from_millis(1));
        assert_eq!(restore.safety_record(&report), None);
        let object = StoredObject {
            key: BackupKey::new("shop/db/app/safety.gz").unwrap(),
            size: 9,
            sha256: "0c".repeat(32),
        };
        report.safety = Some(SafetyBackup {
            id: BackupId::generate(),
            object: object.clone(),
        });
        report.fail("disk full", Timestamp::from_millis(3));
        let safety = restore.safety_record(&report).unwrap();
        assert_eq!(safety.kind, BackupKind::PreRestore);
        assert_eq!(safety.object(), Some(object));
        assert_eq!(safety.source_id, Some(restore.id));
        assert_eq!(safety.requested_by.as_deref(), Some("admin"));
        assert!(restore.apply(&report));
        assert_eq!(restore.error.as_deref(), Some("disk full"));
        // A restore stores nothing itself.
        assert!(!restore.is_restorable());
        assert!(!record(BackupKind::Restore, JobStatus::Succeeded).is_restorable());
    }

    #[test]
    fn silent_and_undelivered_jobs_are_given_up() {
        let start = Timestamp::EPOCH;
        let after = |secs| start.saturating_add(Duration::from_secs(secs));
        let mut record = record(BackupKind::Scheduled, JobStatus::Queued);
        assert_eq!(record.overdue(start, after(3_599)), None);
        assert_eq!(record.overdue(start, after(3_600)), Some(OFFLINE));
        record.dispatched_at = Some(after(60));
        assert_eq!(record.overdue(after(60), after(7 * 3_600)), None);
        assert_eq!(record.overdue(after(60), after(7 * 3_600 + 60)), Some(LOST));
        record.fail(LOST, after(1));
        assert_eq!(record.overdue(start, after(1_000_000)), None);

        // The node comes back with the outcome: it is not lost.
        let mut report = job(&record);
        report.enter(JobPhase::Dumping, after(1));
        assert!(!record.apply(&report));
        report.object = Some(StoredObject {
            key: record.key.clone(),
            size: 7,
            sha256: "0b".repeat(32),
        });
        report.succeed(after(2));
        assert!(record.apply(&report));
        assert_eq!(record.error, None);
        assert!(record.is_restorable());
    }
}
