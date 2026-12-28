//! SQLite repositories for a remote agent's outbox and applied commands (agent
//! database, `outbox_events` and `applied_commands`).
//!
//! Outbox payloads are stored as JSON through private DTOs: the domain types have
//! no serde, and the stored format must stay stable across releases while an
//! entry waits for the Control Plane.

use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::monitor::{HealthTransition, MonitorEvent, ServiceRef};
use zefir_domain::ports::{AppliedCommandRepository, OutboxRepository, RepositoryError};
use zefir_domain::{
    AppliedCommand, CommandId, Deployment, DeploymentEvent, DeploymentSnapshot, ImageRef,
    OutboxBound, OutboxEntry, OutboxKind, OutboxPayload, OutboxSeq, Release, Timestamp,
};

use super::backup_jobs::JobDto;
use super::rows::{corrupt, get, map_err, millis, parse, timestamp};

// ---------------------------------------------------------------------------
// Payload DTOs
// ---------------------------------------------------------------------------

const PAYLOAD: &str = "outbox_events.payload";

fn field<T>(raw: &str) -> Result<T, RepositoryError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    raw.parse().map_err(|e| corrupt(PAYLOAD, e))
}

#[derive(Serialize, Deserialize)]
struct ServiceRefDto {
    id: String,
    project: String,
    name: String,
}

impl From<&ServiceRef> for ServiceRefDto {
    fn from(service: &ServiceRef) -> Self {
        Self {
            id: service.id.to_string(),
            project: service.project.to_string(),
            name: service.name.to_string(),
        }
    }
}

impl TryFrom<ServiceRefDto> for ServiceRef {
    type Error = RepositoryError;

    fn try_from(dto: ServiceRefDto) -> Result<Self, Self::Error> {
        Ok(Self {
            id: field(&dto.id)?,
            project: field(&dto.project)?,
            name: field(&dto.name)?,
        })
    }
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum MonitorDto {
    HealthChanged {
        service: ServiceRefDto,
        from: String,
        to: String,
        at: i64,
        reason: Option<String>,
    },
    CrashLoop {
        service: ServiceRefDto,
        crashes: u32,
        window_ms: i64,
        at: i64,
    },
    CrashLoopRecovered {
        service: ServiceRefDto,
        at: i64,
    },
    DiskUsage {
        mount: String,
        used_percent: f64,
        threshold: f64,
        raised: bool,
        at: i64,
    },
    AutoRestarted {
        service: ServiceRefDto,
        attempt: u32,
        error: Option<String>,
        at: i64,
    },
    Shedding {
        active: bool,
        services: Vec<ServiceRefDto>,
        at: i64,
    },
}

impl TryFrom<&MonitorEvent> for MonitorDto {
    type Error = RepositoryError;

    fn try_from(event: &MonitorEvent) -> Result<Self, Self::Error> {
        Ok(match event {
            MonitorEvent::HealthChanged {
                service,
                transition,
            } => Self::HealthChanged {
                service: service.into(),
                from: transition.from.as_str().to_owned(),
                to: transition.to.as_str().to_owned(),
                at: transition.at.as_millis(),
                reason: transition.reason.clone(),
            },
            MonitorEvent::CrashLoopStarted {
                service,
                crashes,
                window,
                at,
            } => Self::CrashLoop {
                service: service.into(),
                crashes: *crashes,
                window_ms: millis(*window)?,
                at: at.as_millis(),
            },
            MonitorEvent::CrashLoopRecovered { service, at } => Self::CrashLoopRecovered {
                service: service.into(),
                at: at.as_millis(),
            },
            MonitorEvent::DiskUsage {
                mount,
                used_percent,
                threshold,
                raised,
                at,
            } => Self::DiskUsage {
                mount: mount.clone(),
                used_percent: *used_percent,
                threshold: *threshold,
                raised: *raised,
                at: at.as_millis(),
            },
            MonitorEvent::AutoRestarted {
                service,
                attempt,
                error,
                at,
            } => Self::AutoRestarted {
                service: service.into(),
                attempt: *attempt,
                error: error.clone(),
                at: at.as_millis(),
            },
            MonitorEvent::Shedding {
                active,
                services,
                at,
            } => Self::Shedding {
                active: *active,
                services: services.iter().map(ServiceRefDto::from).collect(),
                at: at.as_millis(),
            },
        })
    }
}

impl TryFrom<MonitorDto> for MonitorEvent {
    type Error = RepositoryError;

    fn try_from(dto: MonitorDto) -> Result<Self, Self::Error> {
        let at = Timestamp::from_millis;
        Ok(match dto {
            MonitorDto::HealthChanged {
                service,
                from,
                to,
                at: when,
                reason,
            } => Self::HealthChanged {
                service: service.try_into()?,
                transition: HealthTransition {
                    from: field(&from)?,
                    to: field(&to)?,
                    at: at(when),
                    reason,
                },
            },
            MonitorDto::CrashLoop {
                service,
                crashes,
                window_ms,
                at: when,
            } => Self::CrashLoopStarted {
                service: service.try_into()?,
                crashes,
                window: u64::try_from(window_ms)
                    .map(Duration::from_millis)
                    .map_err(|e| corrupt(PAYLOAD, e))?,
                at: at(when),
            },
            MonitorDto::CrashLoopRecovered { service, at: when } => Self::CrashLoopRecovered {
                service: service.try_into()?,
                at: at(when),
            },
            MonitorDto::DiskUsage {
                mount,
                used_percent,
                threshold,
                raised,
                at: when,
            } => Self::DiskUsage {
                mount,
                used_percent,
                threshold,
                raised,
                at: at(when),
            },
            MonitorDto::AutoRestarted {
                service,
                attempt,
                error,
                at: when,
            } => Self::AutoRestarted {
                service: service.try_into()?,
                attempt,
                error,
                at: at(when),
            },
            MonitorDto::Shedding {
                active,
                services,
                at: when,
            } => Self::Shedding {
                active,
                services: services
                    .into_iter()
                    .map(ServiceRef::try_from)
                    .collect::<Result<_, _>>()?,
                at: at(when),
            },
        })
    }
}

#[derive(Serialize, Deserialize)]
struct DeploymentDto {
    id: String,
    service_id: String,
    release_id: String,
    status: String,
    trigger: String,
    started_at: i64,
    finished_at: Option<i64>,
    error: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct DeploymentEventDto {
    status: String,
    message: String,
    /// Absent in rows written before plan 0008.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    at: i64,
}

#[derive(Serialize, Deserialize)]
struct ReleaseDto {
    id: String,
    service_id: String,
    image: String,
    digest: Option<String>,
    created_at: i64,
    deployed_at: Option<i64>,
}

#[derive(Serialize, Deserialize)]
struct SnapshotDto {
    deployment: DeploymentDto,
    events: Vec<DeploymentEventDto>,
    release: ReleaseDto,
}

impl From<&DeploymentSnapshot> for SnapshotDto {
    fn from(snapshot: &DeploymentSnapshot) -> Self {
        let d = &snapshot.deployment;
        let r = &snapshot.release;
        Self {
            deployment: DeploymentDto {
                id: d.id.to_string(),
                service_id: d.service_id.to_string(),
                release_id: d.release_id.to_string(),
                status: d.status.as_str().to_owned(),
                trigger: d.trigger.as_str().to_owned(),
                started_at: d.started_at.as_millis(),
                finished_at: d.finished_at.map(Timestamp::as_millis),
                error: d.error.clone(),
            },
            events: snapshot
                .events
                .iter()
                .map(|e| DeploymentEventDto {
                    status: e.status.as_str().to_owned(),
                    message: e.message.clone(),
                    output: e.output.clone(),
                    at: e.at.as_millis(),
                })
                .collect(),
            release: ReleaseDto {
                id: r.id.to_string(),
                service_id: r.service_id.to_string(),
                image: r.image.as_str().to_owned(),
                digest: r.digest.as_ref().map(|i| i.as_str().to_owned()),
                created_at: r.created_at.as_millis(),
                deployed_at: r.deployed_at.map(Timestamp::as_millis),
            },
        }
    }
}

impl TryFrom<SnapshotDto> for DeploymentSnapshot {
    type Error = RepositoryError;

    fn try_from(dto: SnapshotDto) -> Result<Self, Self::Error> {
        let d = dto.deployment;
        let deployment = Deployment {
            id: field(&d.id)?,
            service_id: field(&d.service_id)?,
            release_id: field(&d.release_id)?,
            node_id: None,
            rollout_id: None,
            status: field(&d.status)?,
            trigger: field(&d.trigger)?,
            started_at: Timestamp::from_millis(d.started_at),
            finished_at: d.finished_at.map(Timestamp::from_millis),
            error: d.error,
        };
        let events = dto
            .events
            .into_iter()
            .map(|e| {
                Ok(DeploymentEvent {
                    deployment_id: deployment.id,
                    status: field(&e.status)?,
                    message: e.message,
                    output: e.output,
                    at: Timestamp::from_millis(e.at),
                })
            })
            .collect::<Result<_, RepositoryError>>()?;
        let r = dto.release;
        let release = Release {
            id: field(&r.id)?,
            service_id: field(&r.service_id)?,
            image: field(&r.image)?,
            digest: r.digest.as_deref().map(field::<ImageRef>).transpose()?,
            created_at: Timestamp::from_millis(r.created_at),
            deployed_at: r.deployed_at.map(Timestamp::from_millis),
        };
        Ok(Self {
            deployment,
            events,
            release,
        })
    }
}

fn encode(payload: &OutboxPayload) -> Result<String, RepositoryError> {
    let json = match payload {
        OutboxPayload::Monitor(event) => serde_json::to_string(&MonitorDto::try_from(event)?),
        OutboxPayload::Deployment(snapshot) => serde_json::to_string(&SnapshotDto::from(snapshot)),
        OutboxPayload::BackupJob(job) => serde_json::to_string(&JobDto::from(job)),
    };
    json.map_err(|e| corrupt(PAYLOAD, e))
}

fn decode(kind: OutboxKind, json: &str) -> Result<OutboxPayload, RepositoryError> {
    Ok(match kind {
        OutboxKind::Monitor => OutboxPayload::Monitor(
            serde_json::from_str::<MonitorDto>(json)
                .map_err(|e| corrupt(PAYLOAD, e))?
                .try_into()?,
        ),
        OutboxKind::Deployment => OutboxPayload::Deployment(
            serde_json::from_str::<SnapshotDto>(json)
                .map_err(|e| corrupt(PAYLOAD, e))?
                .try_into()?,
        ),
        OutboxKind::BackupJob => OutboxPayload::BackupJob(
            serde_json::from_str::<JobDto>(json)
                .map_err(|e| corrupt(PAYLOAD, e))?
                .try_into()?,
        ),
    })
}

// ---------------------------------------------------------------------------
// Outbox
// ---------------------------------------------------------------------------

fn seq_column(row: &SqliteRow, column: &str) -> Result<OutboxSeq, RepositoryError> {
    let raw: i64 = get(row, column)?;
    u64::try_from(raw)
        .map(OutboxSeq::new)
        .map_err(|e| corrupt(column, e))
}

fn seq_param(seq: OutboxSeq) -> i64 {
    // Sequence numbers come from SQLite's INTEGER rowid, so they always fit; a
    // larger value means "everything".
    i64::try_from(seq.get()).unwrap_or(i64::MAX)
}

fn count_param(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

/// [`OutboxRepository`] backed by the agent database, bounded by an
/// [`OutboxBound`].
///
/// Sequence numbers are the `AUTOINCREMENT` row ids of `outbox_events`, so they are
/// never reused, even after every entry was acknowledged. Appends run in an
/// immediate transaction, so concurrent writers on several connections queue
/// on the write lock instead of failing.
#[derive(Debug, Clone)]
pub struct SqliteOutboxRepository {
    pool: SqlitePool,
    bound: OutboxBound,
}

impl SqliteOutboxRepository {
    /// Wraps a pool opened with [`super::Schema::Agent`], bounded by `bound`.
    #[must_use]
    pub fn new(pool: SqlitePool, bound: OutboxBound) -> Self {
        Self { pool, bound }
    }

    /// The bound applied by [`OutboxRepository::append`].
    #[must_use]
    pub fn bound(&self) -> OutboxBound {
        self.bound
    }
}

#[async_trait]
impl OutboxRepository for SqliteOutboxRepository {
    async fn append(
        &self,
        payload: &OutboxPayload,
        at: Timestamp,
    ) -> Result<OutboxSeq, RepositoryError> {
        let kind = payload.kind();
        let json = encode(payload)?;
        // `BEGIN IMMEDIATE` takes the write lock up front (waiting up to the
        // busy timeout). A deferred transaction would read the count first and
        // then fail with `SQLITE_BUSY_SNAPSHOT`, without waiting, when another
        // connection wrote in between.
        let mut tx = self
            .pool
            .begin_with("BEGIN IMMEDIATE")
            .await
            .map_err(map_err)?;

        let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM outbox_events")
            .fetch_one(&mut *tx)
            .await
            .map_err(map_err)?;
        let stored = usize::try_from(stored).map_err(|e| corrupt("outbox_events", e))?;
        let overflow = self.bound.overflow(stored, 1);
        if overflow > 0 {
            // The policy only ever drops the oldest `overflow` entries of a kind, so
            // those are the only candidates; no need to load the whole outbox.
            let mut candidates = Vec::new();
            for candidate_kind in OutboxKind::ALL {
                let rows = sqlx::query(
                    "SELECT seq FROM outbox_events WHERE kind = ? ORDER BY seq LIMIT ?",
                )
                .bind(candidate_kind.as_str())
                .bind(count_param(overflow))
                .fetch_all(&mut *tx)
                .await
                .map_err(map_err)?;
                for row in &rows {
                    candidates.push((seq_column(row, "seq")?, candidate_kind));
                }
            }
            // A bound over the candidates that keeps exactly `overflow` evictions.
            let local = OutboxBound::new((candidates.len() + 1).saturating_sub(overflow).max(1))
                .map_err(|e| corrupt("outbox bound", e))?;
            for seq in local.evictions(candidates, 1) {
                sqlx::query("DELETE FROM outbox_events WHERE seq = ?")
                    .bind(seq_param(seq))
                    .execute(&mut *tx)
                    .await
                    .map_err(map_err)?;
            }
        }

        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO outbox_events (kind, payload, created_at) VALUES (?, ?, ?) \
             RETURNING seq",
        )
        .bind(kind.as_str())
        .bind(json)
        .bind(at.as_millis())
        .fetch_one(&mut *tx)
        .await
        .map_err(map_err)?;
        tx.commit().await.map_err(map_err)?;
        u64::try_from(seq)
            .map(OutboxSeq::new)
            .map_err(|e| corrupt("outbox_events.seq", e))
    }

    async fn head(&self) -> Result<OutboxSeq, RepositoryError> {
        // `sqlite_sequence` keeps the highest seq ever assigned, even once the
        // entries are deleted; it has no row before the first insert.
        let head: Option<i64> =
            sqlx::query_scalar("SELECT seq FROM sqlite_sequence WHERE name = 'outbox_events'")
                .fetch_optional(&self.pool)
                .await
                .map_err(map_err)?;
        head.map_or(Ok(OutboxSeq::ZERO), |seq| {
            u64::try_from(seq)
                .map(OutboxSeq::new)
                .map_err(|e| corrupt("sqlite_sequence", e))
        })
    }

    async fn pending(
        &self,
        after: OutboxSeq,
        limit: usize,
    ) -> Result<Vec<OutboxEntry>, RepositoryError> {
        sqlx::query(
            "SELECT seq, kind, payload, created_at FROM outbox_events WHERE seq > ? \
             ORDER BY seq LIMIT ?",
        )
        .bind(seq_param(after))
        .bind(count_param(limit))
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(|row| {
            let kind: OutboxKind = parse(row, "kind")?;
            let json: String = get(row, "payload")?;
            Ok(OutboxEntry {
                seq: seq_column(row, "seq")?,
                payload: decode(kind, &json)?,
                created_at: timestamp(row, "created_at")?,
            })
        })
        .collect()
    }

    async fn ack(&self, up_to: OutboxSeq) -> Result<u64, RepositoryError> {
        let result = sqlx::query("DELETE FROM outbox_events WHERE seq <= ?")
            .bind(seq_param(up_to))
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected())
    }

    async fn count(&self) -> Result<u64, RepositoryError> {
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM outbox_events")
            .fetch_one(&self.pool)
            .await
            .map_err(map_err)?;
        u64::try_from(count).map_err(|e| corrupt("outbox_events", e))
    }
}

// ---------------------------------------------------------------------------
// Applied commands
// ---------------------------------------------------------------------------

/// [`AppliedCommandRepository`] backed by the agent database. The outcome is stored
/// as an opaque BLOB.
#[derive(Debug, Clone)]
pub struct SqliteAppliedCommandRepository {
    pool: SqlitePool,
}

impl SqliteAppliedCommandRepository {
    /// Wraps a pool opened with [`super::Schema::Agent`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl AppliedCommandRepository for SqliteAppliedCommandRepository {
    async fn record(&self, command: &AppliedCommand) -> Result<bool, RepositoryError> {
        let result = sqlx::query(
            "INSERT INTO applied_commands (command_id, kind, applied_at, outcome) \
             VALUES (?, ?, ?, ?) ON CONFLICT (command_id) DO NOTHING",
        )
        .bind(command.id.to_string())
        .bind(&command.kind)
        .bind(command.applied_at.as_millis())
        .bind(&command.outcome)
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }

    async fn get(&self, id: CommandId) -> Result<Option<AppliedCommand>, RepositoryError> {
        sqlx::query(
            "SELECT command_id, kind, applied_at, outcome FROM applied_commands \
             WHERE command_id = ?",
        )
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_err)?
        .as_ref()
        .map(|row| {
            Ok(AppliedCommand {
                id: parse(row, "command_id")?,
                kind: get(row, "kind")?,
                outcome: get(row, "outcome")?,
                applied_at: timestamp(row, "applied_at")?,
            })
        })
        .transpose()
    }

    async fn prune(&self, before: Timestamp) -> Result<u64, RepositoryError> {
        let result = sqlx::query("DELETE FROM applied_commands WHERE applied_at < ?")
            .bind(before.as_millis())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected())
    }
}
