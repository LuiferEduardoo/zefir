//! SQLite implementation of the update repository.

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::Timestamp;
use zefir_domain::ports::{RepositoryError, UpdateRepository};
use zefir_domain::update::{
    MaintenanceWindow, PendingRequest, ReleaseInfo, UpdateSettings, UpdateState, Version,
};

use super::rows::{corrupt, get, map_err, parse};

/// [`UpdateRepository`] backed by the Control Plane database (tables
/// `update_settings` and `update_state`, one row each).
#[derive(Debug, Clone)]
pub struct SqliteUpdateRepository {
    pool: SqlitePool,
}

impl SqliteUpdateRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn version(row: &SqliteRow, column: &str) -> Result<Option<Version>, RepositoryError> {
    get::<Option<String>>(row, column)?
        .map(|raw| Version::parse(&raw).map_err(|e| corrupt(column, e)))
        .transpose()
}

fn minutes(row: &SqliteRow, column: &str) -> Result<u16, RepositoryError> {
    let raw: i64 = get(row, column)?;
    u16::try_from(raw).map_err(|e| corrupt(column, e))
}

fn state_from_row(row: &SqliteRow) -> Result<UpdateState, RepositoryError> {
    let latest = match version(row, "latest_version")? {
        Some(version) => Some(ReleaseInfo {
            version,
            name: get::<Option<String>>(row, "latest_name")?.unwrap_or_default(),
            notes: get::<Option<String>>(row, "latest_notes")?.unwrap_or_default(),
            url: get::<Option<String>>(row, "latest_url")?.unwrap_or_default(),
            published_at: get::<Option<String>>(row, "latest_published_at")?.unwrap_or_default(),
            installable: get::<Option<bool>>(row, "latest_installable")?.unwrap_or(false),
        }),
        None => None,
    };
    let request = match (
        version(row, "request_version")?,
        get::<Option<i64>>(row, "requested_at")?,
    ) {
        (Some(version), Some(at)) => Some(PendingRequest {
            version,
            requested_at: Timestamp::from_millis(at),
        }),
        _ => None,
    };
    Ok(UpdateState {
        checked_at: get::<Option<i64>>(row, "checked_at")?.map(Timestamp::from_millis),
        check_error: get(row, "check_error")?,
        latest,
        request,
        seen_run: get(row, "seen_run")?,
        skipped: version(row, "skipped_version")?,
    })
}

#[async_trait]
impl UpdateRepository for SqliteUpdateRepository {
    async fn settings(&self) -> Result<UpdateSettings, RepositoryError> {
        let row = sqlx::query("SELECT mode, window_start, window_end FROM update_settings")
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?;
        let Some(row) = row else {
            return Ok(UpdateSettings::default());
        };
        Ok(UpdateSettings {
            mode: parse(&row, "mode")?,
            window: MaintenanceWindow::from_minutes(
                minutes(&row, "window_start")?,
                minutes(&row, "window_end")?,
            )
            .map_err(|e| corrupt("window", e))?,
        })
    }

    async fn save_settings(&self, settings: &UpdateSettings) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO update_settings (id, mode, window_start, window_end) VALUES (1, ?, ?, ?) \
             ON CONFLICT (id) DO UPDATE SET mode = excluded.mode, \
             window_start = excluded.window_start, window_end = excluded.window_end",
        )
        .bind(settings.mode.as_str())
        .bind(i64::from(settings.window.start_minutes()))
        .bind(i64::from(settings.window.end_minutes()))
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn state(&self) -> Result<UpdateState, RepositoryError> {
        let row = sqlx::query(
            "SELECT checked_at, check_error, latest_version, latest_name, latest_notes, \
             latest_url, latest_published_at, latest_installable, request_version, \
             requested_at, seen_run, skipped_version FROM update_state",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(map_err)?;
        row.as_ref()
            .map_or_else(|| Ok(UpdateState::default()), state_from_row)
    }

    async fn save_state(&self, state: &UpdateState) -> Result<(), RepositoryError> {
        let latest = state.latest.as_ref();
        sqlx::query(
            "INSERT INTO update_state (id, checked_at, check_error, latest_version, latest_name, \
             latest_notes, latest_url, latest_published_at, latest_installable, \
             request_version, requested_at, seen_run, skipped_version) \
             VALUES (1, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?) \
             ON CONFLICT (id) DO UPDATE SET checked_at = excluded.checked_at, \
             check_error = excluded.check_error, latest_version = excluded.latest_version, \
             latest_name = excluded.latest_name, latest_notes = excluded.latest_notes, \
             latest_url = excluded.latest_url, \
             latest_published_at = excluded.latest_published_at, \
             latest_installable = excluded.latest_installable, \
             request_version = excluded.request_version, requested_at = excluded.requested_at, \
             seen_run = excluded.seen_run, skipped_version = excluded.skipped_version",
        )
        .bind(state.checked_at.map(Timestamp::as_millis))
        .bind(&state.check_error)
        .bind(latest.map(|l| l.version.to_string()))
        .bind(latest.map(|l| l.name.clone()))
        .bind(latest.map(|l| l.notes.clone()))
        .bind(latest.map(|l| l.url.clone()))
        .bind(latest.map(|l| l.published_at.clone()))
        .bind(latest.map(|l| l.installable))
        .bind(state.request.as_ref().map(|r| r.version.to_string()))
        .bind(state.request.as_ref().map(|r| r.requested_at.as_millis()))
        .bind(&state.seen_run)
        .bind(state.skipped.as_ref().map(ToString::to_string))
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }
}
