//! SQLite repository of the fleet's nodes (`cp.db`: `nodes`, `node_tags`).

use std::collections::BTreeSet;

use async_trait::async_trait;
use sqlx::sqlite::SqlitePool;
use zefir_domain::ports::{NodeRepository, RepositoryError};
use zefir_domain::{Node, NodeId, NodeRecord, NodeStatus, NodeTag, Timestamp};

use super::rows::{corrupt, get, map_err, not_found, parse, timestamp};

/// [`NodeRepository`] backed by the Control Plane database.
///
/// Liveness updates are single `UPDATE … RETURNING` statements whose `CASE`
/// mirrors [`NodeStatus::connected`] and [`NodeStatus::disconnected`], so a
/// concurrent revocation is never overwritten.
#[derive(Debug, Clone)]
pub struct SqliteNodeRepository {
    pool: SqlitePool,
}

impl SqliteNodeRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn status(raw: &str) -> Result<NodeStatus, RepositoryError> {
    raw.parse().map_err(|e| corrupt("status", e))
}

#[async_trait]
impl NodeRepository for SqliteNodeRepository {
    async fn insert(&self, node: &Node) -> Result<(), RepositoryError> {
        let mut tx = self.pool.begin().await.map_err(map_err)?;
        sqlx::query(
            "INSERT INTO nodes (id, name, status, cert_fingerprint, last_seen_at, created_at) \
             VALUES (?, ?, ?, NULL, NULL, ?)",
        )
        .bind(node.id.to_string())
        .bind(node.name.as_str())
        .bind(NodeStatus::Pending.as_str())
        .bind(node.created_at.as_millis())
        .execute(&mut *tx)
        .await
        .map_err(map_err)?;
        for tag in &node.tags {
            sqlx::query("INSERT INTO node_tags (node_id, tag) VALUES (?, ?)")
                .bind(node.id.to_string())
                .bind(tag.as_str())
                .execute(&mut *tx)
                .await
                .map_err(map_err)?;
        }
        tx.commit().await.map_err(map_err)
    }

    async fn get(&self, id: NodeId) -> Result<Option<NodeRecord>, RepositoryError> {
        let Some(row) = sqlx::query(
            "SELECT id, name, status, last_seen_at, created_at FROM nodes WHERE id = ?",
        )
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_err)?
        else {
            return Ok(None);
        };
        let tags = sqlx::query_scalar::<_, String>(
            "SELECT tag FROM node_tags WHERE node_id = ? ORDER BY tag",
        )
        .bind(id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .into_iter()
        .map(|raw| NodeTag::new(raw).map_err(|e| corrupt("tag", e)))
        .collect::<Result<BTreeSet<_>, _>>()?;
        Ok(Some(NodeRecord {
            node: Node {
                id: parse(&row, "id")?,
                name: parse(&row, "name")?,
                tags,
                created_at: timestamp(&row, "created_at")?,
            },
            status: status(&get::<String>(&row, "status")?)?,
            last_seen_at: get::<Option<i64>>(&row, "last_seen_at")?.map(Timestamp::from_millis),
        }))
    }

    async fn record_seen(&self, id: NodeId, at: Timestamp) -> Result<NodeStatus, RepositoryError> {
        // Every `SET` expression reads the row as it was before the update.
        let raw = sqlx::query_scalar::<_, String>(
            "UPDATE nodes SET \
               status = CASE status WHEN 'revoked' THEN 'revoked' ELSE 'online' END, \
               last_seen_at = CASE status WHEN 'revoked' THEN last_seen_at ELSE ? END \
             WHERE id = ? RETURNING status",
        )
        .bind(at.as_millis())
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_err)?
        .ok_or_else(|| not_found("node", &id))?;
        status(&raw)
    }

    async fn record_disconnected(&self, id: NodeId) -> Result<NodeStatus, RepositoryError> {
        let raw = sqlx::query_scalar::<_, String>(
            "UPDATE nodes SET \
               status = CASE WHEN status IN ('online', 'offline') THEN 'offline' ELSE status END \
             WHERE id = ? RETURNING status",
        )
        .bind(id.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_err)?
        .ok_or_else(|| not_found("node", &id))?;
        status(&raw)
    }
}
