//! SQLite implementation of the agent's record of its backup jobs.

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::backup::{
    BackupJob, BackupKey, DatabaseAccess, DatabaseIdent, DestinationRef, JobPhase, SafetyBackup,
    StoredObject,
};
use zefir_domain::ports::{BackupJobRecord, BackupJobRepository, RepositoryError, StaleUpload};
use zefir_domain::{BackupId, Timestamp};

use super::rows::{corrupt, get, map_err, not_found, parse, timestamp};

/// The stored form of a [`StoredObject`].
#[derive(Serialize, Deserialize)]
pub(super) struct ObjectDto {
    key: String,
    size: u64,
    sha256: String,
}

impl From<&StoredObject> for ObjectDto {
    fn from(object: &StoredObject) -> Self {
        Self {
            key: object.key.to_string(),
            size: object.size,
            sha256: object.sha256.clone(),
        }
    }
}

impl TryFrom<ObjectDto> for StoredObject {
    type Error = RepositoryError;

    fn try_from(dto: ObjectDto) -> Result<Self, Self::Error> {
        Ok(Self {
            key: BackupKey::new(dto.key).map_err(|e| corrupt("backup object", e))?,
            size: dto.size,
            sha256: dto.sha256,
        })
    }
}

/// The stored form of a [`SafetyBackup`].
#[derive(Serialize, Deserialize)]
pub(super) struct SafetyDto {
    id: String,
    object: ObjectDto,
}

impl From<&SafetyBackup> for SafetyDto {
    fn from(safety: &SafetyBackup) -> Self {
        Self {
            id: safety.id.to_string(),
            object: (&safety.object).into(),
        }
    }
}

impl TryFrom<SafetyDto> for SafetyBackup {
    type Error = RepositoryError;

    fn try_from(dto: SafetyDto) -> Result<Self, Self::Error> {
        Ok(Self {
            id: dto.id.parse().map_err(|e| corrupt("safety backup", e))?,
            object: dto.object.try_into()?,
        })
    }
}

/// The stored form of a [`BackupJob`] in the outbox.
#[derive(Serialize, Deserialize)]
pub(super) struct JobDto {
    id: String,
    service_id: String,
    kind: String,
    status: String,
    phase: Option<String>,
    object: Option<ObjectDto>,
    safety: Option<SafetyDto>,
    error: Option<String>,
    created_at: i64,
    started_at: Option<i64>,
    finished_at: Option<i64>,
}

impl From<&BackupJob> for JobDto {
    fn from(job: &BackupJob) -> Self {
        Self {
            id: job.id.to_string(),
            service_id: job.service_id.to_string(),
            kind: job.kind.as_str().to_owned(),
            status: job.status.as_str().to_owned(),
            phase: job.phase.map(|phase| phase.as_str().to_owned()),
            object: job.object.as_ref().map(ObjectDto::from),
            safety: job.safety.as_ref().map(SafetyDto::from),
            error: job.error.clone(),
            created_at: job.created_at.as_millis(),
            started_at: job.started_at.map(Timestamp::as_millis),
            finished_at: job.finished_at.map(Timestamp::as_millis),
        }
    }
}

impl TryFrom<JobDto> for BackupJob {
    type Error = RepositoryError;

    fn try_from(dto: JobDto) -> Result<Self, Self::Error> {
        fn field<T>(raw: &str) -> Result<T, RepositoryError>
        where
            T: std::str::FromStr,
            T::Err: std::fmt::Display,
        {
            raw.parse().map_err(|e| corrupt("backup job", e))
        }
        Ok(Self {
            id: field(&dto.id)?,
            service_id: field(&dto.service_id)?,
            kind: field(&dto.kind)?,
            status: field(&dto.status)?,
            phase: dto.phase.as_deref().map(field).transpose()?,
            object: dto.object.map(StoredObject::try_from).transpose()?,
            safety: dto.safety.map(SafetyBackup::try_from).transpose()?,
            error: dto.error,
            created_at: Timestamp::from_millis(dto.created_at),
            started_at: dto.started_at.map(Timestamp::from_millis),
            finished_at: dto.finished_at.map(Timestamp::from_millis),
        })
    }
}

fn encode<T: Serialize>(value: Option<T>) -> Result<Option<String>, RepositoryError> {
    value
        .map(|v| serde_json::to_string(&v).map_err(|e| RepositoryError::Backend(Box::new(e))))
        .transpose()
}

fn decode<D, T>(row: &SqliteRow, column: &str) -> Result<Option<T>, RepositoryError>
where
    D: for<'de> Deserialize<'de>,
    T: TryFrom<D, Error = RepositoryError>,
{
    get::<Option<String>>(row, column)?
        .map(|raw| {
            serde_json::from_str::<D>(&raw)
                .map_err(|e| corrupt(column, e))?
                .try_into()
        })
        .transpose()
}

/// Reads a nullable column holding a domain value as text.
pub(super) fn parse_optional<T>(row: &SqliteRow, column: &str) -> Result<Option<T>, RepositoryError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    get::<Option<String>>(row, column)?
        .map(|raw| raw.parse().map_err(|e| corrupt(column, e)))
        .transpose()
}

/// Reads the `engine`, `database`, `username` and `password_key` columns.
pub(super) fn access_from_row(row: &SqliteRow) -> Result<DatabaseAccess, RepositoryError> {
    Ok(DatabaseAccess {
        engine: parse(row, "engine")?,
        database: parse_optional::<DatabaseIdent>(row, "database")?,
        username: parse(row, "username")?,
        password_key: parse(row, "password_key")?,
    })
}

fn record_from_row(row: &SqliteRow) -> Result<BackupJobRecord, RepositoryError> {
    let upload_key = parse_optional::<BackupKey>(row, "upload_key")?;
    let upload_id: Option<String> = get(row, "upload_id")?;
    Ok(BackupJobRecord {
        job: BackupJob {
            id: parse(row, "id")?,
            service_id: parse(row, "service_id")?,
            kind: parse(row, "kind")?,
            status: parse(row, "status")?,
            phase: parse_optional(row, "phase")?,
            object: decode::<ObjectDto, _>(row, "object")?,
            safety: decode::<SafetyDto, _>(row, "safety")?,
            error: get(row, "error")?,
            created_at: timestamp(row, "created_at")?,
            started_at: optional_timestamp(row, "started_at")?,
            finished_at: optional_timestamp(row, "finished_at")?,
        },
        access: access_from_row(row)?,
        destination: parse(row, "destination")?,
        upload: upload_key.zip(upload_id),
        needs_cleanup: get(row, "needs_cleanup")?,
    })
}

pub(super) fn optional_timestamp(
    row: &SqliteRow,
    column: &str,
) -> Result<Option<Timestamp>, RepositoryError> {
    Ok(get::<Option<i64>>(row, column)?.map(Timestamp::from_millis))
}

/// [`BackupJobRepository`] backed by the agent database.
#[derive(Debug, Clone)]
pub struct SqliteBackupJobRepository {
    pool: SqlitePool,
}

impl SqliteBackupJobRepository {
    /// Wraps a pool opened with [`super::Schema::Agent`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    async fn select(&self, sql: &'static str) -> Result<Vec<BackupJobRecord>, RepositoryError> {
        sqlx::query(sql)
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?
            .iter()
            .map(record_from_row)
            .collect()
    }
}

#[async_trait]
impl BackupJobRepository for SqliteBackupJobRepository {
    async fn insert(&self, record: &BackupJobRecord) -> Result<bool, RepositoryError> {
        let job = &record.job;
        let access = &record.access;
        let result = sqlx::query(
            "INSERT INTO backup_jobs (id, service_id, kind, status, engine, database, username, \
             password_key, destination, needs_cleanup, created_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (id) DO NOTHING",
        )
        .bind(job.id.to_string())
        .bind(job.service_id.to_string())
        .bind(job.kind.as_str())
        .bind(job.status.as_str())
        .bind(access.engine.as_str())
        .bind(access.database.as_ref().map(DatabaseIdent::as_str))
        .bind(access.username.as_str())
        .bind(access.password_key.as_str())
        .bind(record.destination.to_string())
        .bind(record.needs_cleanup)
        .bind(job.created_at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }

    async fn update(&self, record: &BackupJobRecord) -> Result<(), RepositoryError> {
        let job = &record.job;
        let upload = record.upload.as_ref();
        let result = sqlx::query(
            "UPDATE backup_jobs SET status = ?, phase = ?, object = ?, safety = ?, \
             upload_key = ?, upload_id = ?, needs_cleanup = ?, error = ?, started_at = ?, \
             finished_at = ? WHERE id = ?",
        )
        .bind(job.status.as_str())
        .bind(job.phase.map(JobPhase::as_str))
        .bind(encode(job.object.as_ref().map(ObjectDto::from))?)
        .bind(encode(job.safety.as_ref().map(SafetyDto::from))?)
        .bind(upload.map(|(key, _)| key.as_str()))
        .bind(upload.map(|(_, id)| id.as_str()))
        .bind(record.needs_cleanup)
        .bind(&job.error)
        .bind(job.started_at.map(Timestamp::as_millis))
        .bind(job.finished_at.map(Timestamp::as_millis))
        .bind(job.id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        if result.rows_affected() == 0 {
            return Err(not_found("backup job", &job.id));
        }
        Ok(())
    }

    async fn get(&self, id: BackupId) -> Result<Option<BackupJobRecord>, RepositoryError> {
        sqlx::query("SELECT * FROM backup_jobs WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(record_from_row)
            .transpose()
    }

    async fn unfinished(&self) -> Result<Vec<BackupJobRecord>, RepositoryError> {
        self.select(
            "SELECT * FROM backup_jobs WHERE status IN ('queued', 'running') \
             ORDER BY created_at, id",
        )
        .await
    }

    async fn needing_cleanup(&self) -> Result<Vec<BackupJobRecord>, RepositoryError> {
        self.select(
            "SELECT * FROM backup_jobs WHERE needs_cleanup = 1 \
             AND status IN ('succeeded', 'failed') ORDER BY created_at, id",
        )
        .await
    }

    async fn stale_uploads(
        &self,
        destination: DestinationRef,
    ) -> Result<Vec<StaleUpload>, RepositoryError> {
        sqlx::query(
            "SELECT id, upload_key, upload_id FROM backup_jobs WHERE upload_id IS NOT NULL \
             AND destination = ? AND status IN ('succeeded', 'failed') ORDER BY created_at, id",
        )
        .bind(destination.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(|row| {
            Ok(StaleUpload {
                job: parse(row, "id")?,
                key: parse(row, "upload_key")?,
                upload_id: get(row, "upload_id")?,
            })
        })
        .collect()
    }

    async fn forget_upload(&self, job: BackupId) -> Result<(), RepositoryError> {
        sqlx::query("UPDATE backup_jobs SET upload_key = NULL, upload_id = NULL WHERE id = ?")
            .bind(job.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(())
    }

    async fn prune(&self, before: Timestamp) -> Result<u64, RepositoryError> {
        let result = sqlx::query(
            "DELETE FROM backup_jobs WHERE status IN ('succeeded', 'failed') \
             AND finished_at < ? AND upload_id IS NULL AND needs_cleanup = 0",
        )
        .bind(before.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected())
    }
}
