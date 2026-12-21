//! SQLite repositories for the alert history and notification channels.

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::monitor::ServiceRef;
use zefir_domain::ports::{AlertChannelRepository, AlertQuery, AlertRepository, RepositoryError};
use zefir_domain::{
    Alert, AlertChannel, AlertChannelId, AlertRecord, AlertStatus, NodeName, SealedSecret,
    Suppression, Timestamp,
};

use super::rows::{corrupt, get, map_err, not_found, parse, timestamp};

/// [`AlertRepository`] backed by the Control Plane database.
#[derive(Debug, Clone)]
pub struct SqliteAlertRepository {
    pool: SqlitePool,
}

impl SqliteAlertRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn optional_timestamp(row: &SqliteRow, column: &str) -> Result<Option<Timestamp>, RepositoryError> {
    Ok(get::<Option<i64>>(row, column)?.map(Timestamp::from_millis))
}

fn record_from_row(row: &SqliteRow) -> Result<AlertRecord, RepositoryError> {
    let service_id: Option<String> = get(row, "service_id")?;
    let service = match service_id {
        Some(id) => Some(ServiceRef {
            id: id.parse().map_err(|e| corrupt("service_id", e))?,
            project: parse(row, "project_name")?,
            name: parse(row, "service_name")?,
        }),
        None => None,
    };
    let node: Option<String> = get(row, "node")?;
    let suppressed: Option<String> = get(row, "suppressed")?;
    Ok(AlertRecord {
        id: parse(row, "id")?,
        alert: Alert {
            kind: parse(row, "kind")?,
            severity: parse(row, "severity")?,
            status: AlertStatus::Firing,
            fingerprint: get(row, "fingerprint")?,
            node: node
                .map(|n| NodeName::new(n).map_err(|e| corrupt("node", e)))
                .transpose()?,
            service,
            title: get(row, "title")?,
            message: get(row, "message")?,
            at: timestamp(row, "created_at")?,
        },
        resolved_at: optional_timestamp(row, "resolved_at")?,
        notified_at: optional_timestamp(row, "notified_at")?,
        suppressed: suppressed
            .map(|s| s.parse().map_err(|e| corrupt("suppressed", e)))
            .transpose()?,
    })
}

#[async_trait]
impl AlertRepository for SqliteAlertRepository {
    async fn insert(&self, record: &AlertRecord) -> Result<(), RepositoryError> {
        let alert = &record.alert;
        let service = alert.service.as_ref();
        sqlx::query(
            "INSERT INTO alerts (id, kind, severity, fingerprint, node, service_id, \
             project_name, service_name, title, message, created_at, resolved_at, \
             notified_at, suppressed) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(record.id.to_string())
        .bind(alert.kind.as_str())
        .bind(alert.severity.as_str())
        .bind(&alert.fingerprint)
        .bind(alert.node.as_ref().map(ToString::to_string))
        .bind(service.map(|s| s.id.to_string()))
        .bind(service.map(|s| s.project.to_string()))
        .bind(service.map(|s| s.name.to_string()))
        .bind(&alert.title)
        .bind(&alert.message)
        .bind(alert.at.as_millis())
        .bind(record.resolved_at.map(Timestamp::as_millis))
        .bind(record.notified_at.map(Timestamp::as_millis))
        .bind(record.suppressed.map(Suppression::as_str))
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn resolve(
        &self,
        fingerprint: &str,
        at: Timestamp,
        notified_at: Option<Timestamp>,
    ) -> Result<bool, RepositoryError> {
        let result = sqlx::query(
            "UPDATE alerts SET resolved_at = ?, notified_at = coalesce(?, notified_at) \
             WHERE id = (SELECT id FROM alerts WHERE fingerprint = ? AND resolved_at IS NULL \
             ORDER BY created_at DESC LIMIT 1)",
        )
        .bind(at.as_millis())
        .bind(notified_at.map(Timestamp::as_millis))
        .bind(fingerprint)
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }

    async fn resolve_all_open(&self, at: Timestamp) -> Result<u64, RepositoryError> {
        let result = sqlx::query("UPDATE alerts SET resolved_at = ? WHERE resolved_at IS NULL")
            .bind(at.as_millis())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected())
    }

    async fn list(&self, query: AlertQuery) -> Result<Vec<AlertRecord>, RepositoryError> {
        let limit = i64::try_from(query.limit).unwrap_or(i64::MAX);
        let rows = sqlx::query(
            "SELECT * FROM alerts WHERE (? IS NULL OR created_at < ?) \
             AND (? = 0 OR resolved_at IS NULL) ORDER BY created_at DESC, id DESC LIMIT ?",
        )
        .bind(query.before.map(Timestamp::as_millis))
        .bind(query.before.map(Timestamp::as_millis))
        .bind(i64::from(query.open_only))
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?;
        rows.iter().map(record_from_row).collect()
    }
}

/// [`AlertChannelRepository`] backed by the Control Plane database. Only the
/// sealed configuration is stored.
#[derive(Debug, Clone)]
pub struct SqliteAlertChannelRepository {
    pool: SqlitePool,
}

impl SqliteAlertChannelRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn channel_from_row(row: &SqliteRow) -> Result<AlertChannel, RepositoryError> {
    Ok(AlertChannel {
        id: parse(row, "id")?,
        name: get(row, "name")?,
        kind: parse(row, "kind")?,
        enabled: get::<i64>(row, "enabled")? != 0,
        min_severity: parse(row, "min_severity")?,
        summary: get(row, "summary")?,
        sealed: SealedSecret {
            key_id: get(row, "key_id")?,
            nonce: get(row, "config_nonce")?,
            ciphertext: get(row, "config_ciphertext")?,
        },
        created_at: timestamp(row, "created_at")?,
        updated_at: timestamp(row, "updated_at")?,
    })
}

#[async_trait]
impl AlertChannelRepository for SqliteAlertChannelRepository {
    async fn insert(&self, c: &AlertChannel) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO alert_channels (id, name, kind, enabled, min_severity, summary, \
             key_id, config_nonce, config_ciphertext, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(c.id.to_string())
        .bind(&c.name)
        .bind(c.kind.as_str())
        .bind(i64::from(c.enabled))
        .bind(c.min_severity.as_str())
        .bind(&c.summary)
        .bind(&c.sealed.key_id)
        .bind(&c.sealed.nonce)
        .bind(&c.sealed.ciphertext)
        .bind(c.created_at.as_millis())
        .bind(c.updated_at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn update(&self, c: &AlertChannel) -> Result<(), RepositoryError> {
        let result = sqlx::query(
            "UPDATE alert_channels SET name = ?, kind = ?, enabled = ?, min_severity = ?, \
             summary = ?, key_id = ?, config_nonce = ?, config_ciphertext = ?, updated_at = ? \
             WHERE id = ?",
        )
        .bind(&c.name)
        .bind(c.kind.as_str())
        .bind(i64::from(c.enabled))
        .bind(c.min_severity.as_str())
        .bind(&c.summary)
        .bind(&c.sealed.key_id)
        .bind(&c.sealed.nonce)
        .bind(&c.sealed.ciphertext)
        .bind(c.updated_at.as_millis())
        .bind(c.id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        if result.rows_affected() == 0 {
            return Err(not_found("alert channel", &c.id));
        }
        Ok(())
    }

    async fn get(&self, id: AlertChannelId) -> Result<Option<AlertChannel>, RepositoryError> {
        sqlx::query("SELECT * FROM alert_channels WHERE id = ?")
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(channel_from_row)
            .transpose()
    }

    async fn list(&self) -> Result<Vec<AlertChannel>, RepositoryError> {
        let rows = sqlx::query("SELECT * FROM alert_channels ORDER BY name")
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?;
        rows.iter().map(channel_from_row).collect()
    }

    async fn delete(&self, id: AlertChannelId) -> Result<bool, RepositoryError> {
        let result = sqlx::query("DELETE FROM alert_channels WHERE id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }
}
