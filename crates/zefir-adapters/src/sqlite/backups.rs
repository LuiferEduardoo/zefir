//! SQLite implementations of the Control Plane's backup repositories:
//! destinations, policies and the history of backups and restores.

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::backup::{
    BackupDestination, BackupPolicy, BackupRecord, DatabaseIdent, DestinationRef, JobPhase,
    JobStatus, S3Location,
};
use zefir_domain::ports::{
    ActiveBackup, BackupDestinationRepository, BackupPolicyRepository, BackupQuery,
    BackupRepository, RepositoryError,
};
use zefir_domain::{
    BackupDestinationId, BackupId, BackupPolicyId, DisplayName, ProjectName, SealedSecret,
    ServiceId, ServiceName, Timestamp,
};

use super::backup_jobs::{access_from_row, optional_timestamp, parse_optional};
use super::rows::{corrupt, get, map_err, not_found, parse, timestamp};

/// [`BackupDestinationRepository`] backed by the Control Plane database. Only
/// the sealed secret key is stored.
#[derive(Debug, Clone)]
pub struct SqliteBackupDestinationRepository {
    pool: SqlitePool,
}

/// [`BackupPolicyRepository`] backed by the Control Plane database.
#[derive(Debug, Clone)]
pub struct SqliteBackupPolicyRepository {
    pool: SqlitePool,
}

/// [`BackupRepository`] backed by the Control Plane database.
#[derive(Debug, Clone)]
pub struct SqliteBackupRepository {
    pool: SqlitePool,
}

impl SqliteBackupDestinationRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

impl SqliteBackupPolicyRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

impl SqliteBackupRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn collect<T>(
    rows: &[SqliteRow],
    read: impl Fn(&SqliteRow) -> Result<T, RepositoryError>,
) -> Result<Vec<T>, RepositoryError> {
    rows.iter().map(read).collect()
}

// --- Destinations ----------------------------------------------------------------

fn destination_from_row(row: &SqliteRow) -> Result<BackupDestination, RepositoryError> {
    Ok(BackupDestination {
        id: parse(row, "id")?,
        name: DisplayName::new(get::<String>(row, "name")?)
            .map_err(|e| corrupt("backup_destinations.name", e))?,
        location: S3Location {
            endpoint: get(row, "endpoint")?,
            region: get(row, "region")?,
            bucket: get(row, "bucket")?,
            prefix: get(row, "prefix")?,
            access_key_id: get(row, "access_key_id")?,
            addressing: parse(row, "addressing")?,
        },
        sealed: SealedSecret {
            key_id: get(row, "key_id")?,
            nonce: get(row, "nonce")?,
            ciphertext: get(row, "ciphertext")?,
        },
        created_at: timestamp(row, "created_at")?,
        updated_at: timestamp(row, "updated_at")?,
    })
}

#[async_trait]
impl BackupDestinationRepository for SqliteBackupDestinationRepository {
    async fn insert(&self, destination: &BackupDestination) -> Result<(), RepositoryError> {
        let location = &destination.location;
        sqlx::query(
            "INSERT INTO backup_destinations (id, name, endpoint, region, bucket, prefix, \
             access_key_id, addressing, key_id, nonce, ciphertext, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(destination.id.to_string())
        .bind(destination.name.as_str())
        .bind(&location.endpoint)
        .bind(&location.region)
        .bind(&location.bucket)
        .bind(&location.prefix)
        .bind(&location.access_key_id)
        .bind(location.addressing.as_str())
        .bind(&destination.sealed.key_id)
        .bind(&destination.sealed.nonce)
        .bind(&destination.sealed.ciphertext)
        .bind(destination.created_at.as_millis())
        .bind(destination.updated_at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn update(&self, destination: &BackupDestination) -> Result<(), RepositoryError> {
        let location = &destination.location;
        let result = sqlx::query(
            "UPDATE backup_destinations SET name = ?, endpoint = ?, region = ?, bucket = ?, \
             prefix = ?, access_key_id = ?, addressing = ?, key_id = ?, nonce = ?, \
             ciphertext = ?, updated_at = ? WHERE id = ?",
        )
        .bind(destination.name.as_str())
        .bind(&location.endpoint)
        .bind(&location.region)
        .bind(&location.bucket)
        .bind(&location.prefix)
        .bind(&location.access_key_id)
        .bind(location.addressing.as_str())
        .bind(&destination.sealed.key_id)
        .bind(&destination.sealed.nonce)
        .bind(&destination.sealed.ciphertext)
        .bind(destination.updated_at.as_millis())
        .bind(destination.id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        if result.rows_affected() == 0 {
            return Err(not_found("backup destination", &destination.id));
        }
        Ok(())
    }

    async fn get(
        &self,
        id: BackupDestinationId,
    ) -> Result<Option<BackupDestination>, RepositoryError> {
        sqlx::query("SELECT * FROM backup_destinations WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(destination_from_row)
            .transpose()
    }

    async fn list(&self) -> Result<Vec<BackupDestination>, RepositoryError> {
        let rows = sqlx::query("SELECT * FROM backup_destinations ORDER BY name")
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?;
        collect(&rows, destination_from_row)
    }

    async fn holds_backups(&self, id: BackupDestinationId) -> Result<bool, RepositoryError> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM backups WHERE destination = ? AND \
             (status IN ('queued', 'running') OR (status = 'succeeded' AND kind <> 'restore')))",
        )
        .bind(id.to_string())
        .fetch_one(&self.pool)
        .await
        .map_err(map_err)
    }

    async fn delete_unused(&self, id: BackupDestinationId) -> Result<bool, RepositoryError> {
        // One statement, so no policy or backup can start using it in between.
        let result = sqlx::query(
            "DELETE FROM backup_destinations WHERE id = ?1 \
             AND NOT EXISTS (SELECT 1 FROM backup_policies WHERE destination_id = ?1) \
             AND NOT EXISTS (SELECT 1 FROM backups WHERE destination = ?1 AND \
             (status IN ('queued', 'running') OR (status = 'succeeded' AND kind <> 'restore')))",
        )
        .bind(id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }
}

// --- Policies --------------------------------------------------------------------

fn policy_from_row(row: &SqliteRow) -> Result<BackupPolicy, RepositoryError> {
    Ok(BackupPolicy {
        id: parse(row, "id")?,
        service_id: parse(row, "service_id")?,
        access: access_from_row(row)?,
        destination: parse_optional(row, "destination_id")?
            .map_or(DestinationRef::Local, DestinationRef::S3),
        schedule: parse(row, "schedule")?,
        keep: get(row, "keep")?,
        next_run_at: optional_timestamp(row, "next_run_at")?,
        created_at: timestamp(row, "created_at")?,
        updated_at: timestamp(row, "updated_at")?,
    })
}

#[async_trait]
impl BackupPolicyRepository for SqliteBackupPolicyRepository {
    async fn insert(&self, policy: &BackupPolicy) -> Result<(), RepositoryError> {
        let access = &policy.access;
        sqlx::query(
            "INSERT INTO backup_policies (id, service_id, engine, database, username, \
             password_key, destination_id, schedule, keep, next_run_at, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(policy.id.to_string())
        .bind(policy.service_id.to_string())
        .bind(access.engine.as_str())
        .bind(access.database.as_ref().map(DatabaseIdent::as_str))
        .bind(access.username.as_str())
        .bind(access.password_key.as_str())
        .bind(policy.destination.s3_id().map(|id| id.to_string()))
        .bind(policy.schedule.to_string())
        .bind(policy.keep)
        .bind(policy.next_run_at.map(Timestamp::as_millis))
        .bind(policy.created_at.as_millis())
        .bind(policy.updated_at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn update(&self, policy: &BackupPolicy) -> Result<(), RepositoryError> {
        let access = &policy.access;
        let result = sqlx::query(
            "UPDATE backup_policies SET engine = ?, database = ?, username = ?, \
             password_key = ?, destination_id = ?, schedule = ?, keep = ?, next_run_at = ?, \
             updated_at = ? WHERE id = ?",
        )
        .bind(access.engine.as_str())
        .bind(access.database.as_ref().map(DatabaseIdent::as_str))
        .bind(access.username.as_str())
        .bind(access.password_key.as_str())
        .bind(policy.destination.s3_id().map(|id| id.to_string()))
        .bind(policy.schedule.to_string())
        .bind(policy.keep)
        .bind(policy.next_run_at.map(Timestamp::as_millis))
        .bind(policy.updated_at.as_millis())
        .bind(policy.id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        if result.rows_affected() == 0 {
            return Err(not_found("backup policy", &policy.id));
        }
        Ok(())
    }

    async fn get(&self, id: BackupPolicyId) -> Result<Option<BackupPolicy>, RepositoryError> {
        sqlx::query("SELECT * FROM backup_policies WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(policy_from_row)
            .transpose()
    }

    async fn list_by_service(
        &self,
        service: ServiceId,
    ) -> Result<Vec<BackupPolicy>, RepositoryError> {
        let rows = sqlx::query(
            "SELECT * FROM backup_policies WHERE service_id = ? ORDER BY created_at, id",
        )
        .bind(service.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?;
        collect(&rows, policy_from_row)
    }

    async fn due(&self, now: Timestamp) -> Result<Vec<BackupPolicy>, RepositoryError> {
        let rows = sqlx::query(
            "SELECT * FROM backup_policies WHERE next_run_at <= ? ORDER BY next_run_at, id",
        )
        .bind(now.as_millis())
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?;
        collect(&rows, policy_from_row)
    }

    async fn reschedule(
        &self,
        policy: &BackupPolicy,
        next: Option<Timestamp>,
    ) -> Result<(), RepositoryError> {
        sqlx::query("UPDATE backup_policies SET next_run_at = ? WHERE id = ? AND next_run_at IS ?")
            .bind(next.map(Timestamp::as_millis))
            .bind(policy.id.to_string())
            .bind(policy.next_run_at.map(Timestamp::as_millis))
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(())
    }

    async fn delete(&self, id: BackupPolicyId) -> Result<bool, RepositoryError> {
        let result = sqlx::query("DELETE FROM backup_policies WHERE id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }
}

// --- History ---------------------------------------------------------------------

fn record_from_row(row: &SqliteRow) -> Result<BackupRecord, RepositoryError> {
    Ok(BackupRecord {
        id: parse(row, "id")?,
        kind: parse(row, "kind")?,
        policy_id: parse_optional(row, "policy_id")?,
        service_id: parse(row, "service_id")?,
        project: parse(row, "project_name")?,
        service: parse(row, "service_name")?,
        node_id: parse(row, "node_id")?,
        access: access_from_row(row)?,
        destination: parse(row, "destination")?,
        key: parse(row, "object_key")?,
        status: parse(row, "status")?,
        phase: parse_optional(row, "phase")?,
        size: get::<Option<i64>>(row, "size")?
            .map(|size| u64::try_from(size).map_err(|e| corrupt("backups.size", e)))
            .transpose()?,
        sha256: get(row, "sha256")?,
        error: get(row, "error")?,
        source_id: parse_optional(row, "source_id")?,
        requested_by: get(row, "requested_by")?,
        created_at: timestamp(row, "created_at")?,
        dispatched_at: optional_timestamp(row, "dispatched_at")?,
        started_at: optional_timestamp(row, "started_at")?,
        finished_at: optional_timestamp(row, "finished_at")?,
        delete_requested_at: optional_timestamp(row, "delete_requested_at")?,
        delete_error: get(row, "delete_error")?,
    })
}

fn size(record: &BackupRecord) -> Result<Option<i64>, RepositoryError> {
    record
        .size
        .map(|size| i64::try_from(size).map_err(|e| corrupt("backup size", e)))
        .transpose()
}

#[async_trait]
impl BackupRepository for SqliteBackupRepository {
    async fn insert(&self, record: &BackupRecord) -> Result<bool, RepositoryError> {
        let access = &record.access;
        // One statement: the check for another active job cannot race.
        let result = sqlx::query(
            "INSERT INTO backups (id, kind, policy_id, service_id, project_name, service_name, \
             node_id, engine, database, username, password_key, destination, object_key, status, \
             phase, size, sha256, error, source_id, requested_by, created_at, dispatched_at, \
             reported_at, started_at, finished_at) \
             SELECT ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, \
             ?18, ?19, ?20, ?21, ?22, ?21, ?23, ?24 \
             WHERE ?14 NOT IN ('queued', 'running') OR NOT EXISTS (SELECT 1 FROM backups \
             WHERE service_id = ?4 AND node_id = ?7 AND status IN ('queued', 'running')) \
             ON CONFLICT (id) DO NOTHING",
        )
        .bind(record.id.to_string())
        .bind(record.kind.as_str())
        .bind(record.policy_id.map(|id| id.to_string()))
        .bind(record.service_id.to_string())
        .bind(record.project.as_str())
        .bind(record.service.as_str())
        .bind(record.node_id.to_string())
        .bind(access.engine.as_str())
        .bind(access.database.as_ref().map(DatabaseIdent::as_str))
        .bind(access.username.as_str())
        .bind(access.password_key.as_str())
        .bind(record.destination.to_string())
        .bind(record.key.as_str())
        .bind(record.status.as_str())
        .bind(record.phase.map(JobPhase::as_str))
        .bind(size(record)?)
        .bind(&record.sha256)
        .bind(&record.error)
        .bind(record.source_id.map(|id| id.to_string()))
        .bind(&record.requested_by)
        .bind(record.created_at.as_millis())
        .bind(record.dispatched_at.map(Timestamp::as_millis))
        .bind(record.started_at.map(Timestamp::as_millis))
        .bind(record.finished_at.map(Timestamp::as_millis))
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }

    async fn get(&self, id: BackupId) -> Result<Option<BackupRecord>, RepositoryError> {
        sqlx::query("SELECT * FROM backups WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(record_from_row)
            .transpose()
    }

    async fn list(&self, query: &BackupQuery) -> Result<Vec<BackupRecord>, RepositoryError> {
        let rows = sqlx::query(
            "SELECT * FROM backups WHERE (?1 IS NULL OR project_name = ?1) \
             AND (?2 IS NULL OR service_name = ?2) ORDER BY created_at DESC, id DESC LIMIT ?3",
        )
        .bind(query.project.as_ref().map(ProjectName::as_str))
        .bind(query.service.as_ref().map(ServiceName::as_str))
        .bind(query.limit)
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?;
        collect(&rows, record_from_row)
    }

    async fn active(&self) -> Result<Vec<ActiveBackup>, RepositoryError> {
        let rows = sqlx::query(
            "SELECT * FROM backups WHERE status IN ('queued', 'running') ORDER BY created_at, id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?;
        collect(&rows, |row| {
            Ok(ActiveBackup {
                record: record_from_row(row)?,
                last_report: timestamp(row, "reported_at")?,
            })
        })
    }

    async fn progress(
        &self,
        record: &BackupRecord,
        expected: JobStatus,
        now: Timestamp,
    ) -> Result<bool, RepositoryError> {
        let result = sqlx::query(
            "UPDATE backups SET status = ?, phase = ?, object_key = ?, size = ?, sha256 = ?, \
             error = ?, dispatched_at = COALESCE(dispatched_at, ?), started_at = ?, \
             finished_at = ?, reported_at = ? WHERE id = ? AND status = ?",
        )
        .bind(record.status.as_str())
        .bind(record.phase.map(JobPhase::as_str))
        .bind(record.key.as_str())
        .bind(size(record)?)
        .bind(&record.sha256)
        .bind(&record.error)
        .bind(record.dispatched_at.map(Timestamp::as_millis))
        .bind(record.started_at.map(Timestamp::as_millis))
        .bind(record.finished_at.map(Timestamp::as_millis))
        .bind(now.as_millis())
        .bind(record.id.to_string())
        .bind(expected.as_str())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }

    async fn mark_dispatched(&self, id: BackupId, now: Timestamp) -> Result<(), RepositoryError> {
        sqlx::query(
            "UPDATE backups SET dispatched_at = ?1, reported_at = ?1 \
             WHERE id = ?2 AND dispatched_at IS NULL",
        )
        .bind(now.as_millis())
        .bind(id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn successes(
        &self,
        policy: BackupPolicyId,
    ) -> Result<Vec<BackupRecord>, RepositoryError> {
        let rows = sqlx::query(
            "SELECT * FROM backups WHERE policy_id = ? AND status = 'succeeded' \
             AND kind IN ('scheduled', 'manual') AND delete_requested_at IS NULL \
             ORDER BY created_at DESC, id DESC",
        )
        .bind(policy.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?;
        collect(&rows, record_from_row)
    }

    async fn request_delete(&self, id: BackupId, now: Timestamp) -> Result<(), RepositoryError> {
        sqlx::query(
            "UPDATE backups SET delete_requested_at = ? \
             WHERE id = ? AND delete_requested_at IS NULL",
        )
        .bind(now.as_millis())
        .bind(id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn pending_deletes(&self) -> Result<Vec<BackupRecord>, RepositoryError> {
        let rows = sqlx::query(
            "SELECT * FROM backups WHERE delete_requested_at IS NOT NULL \
             ORDER BY delete_requested_at, id",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?;
        collect(&rows, record_from_row)
    }

    async fn set_delete_error(&self, id: BackupId, error: &str) -> Result<(), RepositoryError> {
        sqlx::query("UPDATE backups SET delete_error = ? WHERE id = ?")
            .bind(error)
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(())
    }

    async fn delete(&self, id: BackupId) -> Result<bool, RepositoryError> {
        let result = sqlx::query("DELETE FROM backups WHERE id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }
}
