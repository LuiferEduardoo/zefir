//! SQLite repository of the fleet's nodes (`cp.db`: `nodes`, `node_tags`, and the
//! adoption of node-less `deployments` by the local node).

use std::collections::BTreeSet;

use async_trait::async_trait;
use sqlx::sqlite::{SqliteConnection, SqlitePool, SqliteRow};
use zefir_domain::ports::{NodeRepository, RepositoryError};
use zefir_domain::{
    Node, NodeCertificate, NodeId, NodeName, NodeRecord, NodeStatus, NodeTag, Timestamp,
};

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

macro_rules! select_nodes {
    ($tail:literal) => {
        concat!(
            "SELECT id, name, status, last_seen_at, created_at, local, agent_version, ",
            "cert_fingerprint, cert_not_after, prev_cert_fingerprint, prev_cert_not_after ",
            "FROM nodes ",
            $tail
        )
    };
}

/// A certificate from its fingerprint and expiry columns: both or neither.
fn certificate(
    row: &SqliteRow,
    fingerprint: &str,
    not_after: &str,
) -> Result<Option<NodeCertificate>, RepositoryError> {
    match (
        get::<Option<String>>(row, fingerprint)?,
        get::<Option<i64>>(row, not_after)?,
    ) {
        (Some(fingerprint), Some(not_after)) => Ok(Some(NodeCertificate {
            fingerprint,
            not_after: Timestamp::from_millis(not_after),
        })),
        (None, None) => Ok(None),
        _ => Err(corrupt(
            fingerprint,
            format!("set without `{not_after}` (or the reverse)"),
        )),
    }
}

impl SqliteNodeRepository {
    async fn tags(&self, id: NodeId) -> Result<BTreeSet<NodeTag>, RepositoryError> {
        sqlx::query_scalar::<_, String>("SELECT tag FROM node_tags WHERE node_id = ? ORDER BY tag")
            .bind(id.to_string())
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?
            .into_iter()
            .map(|raw| NodeTag::new(raw).map_err(|e| corrupt("tag", e)))
            .collect()
    }

    async fn record(&self, row: &SqliteRow) -> Result<NodeRecord, RepositoryError> {
        let id: NodeId = parse(row, "id")?;
        Ok(NodeRecord {
            node: Node {
                id,
                name: parse(row, "name")?,
                tags: self.tags(id).await?,
                created_at: timestamp(row, "created_at")?,
            },
            status: status(&get::<String>(row, "status")?)?,
            last_seen_at: get::<Option<i64>>(row, "last_seen_at")?.map(Timestamp::from_millis),
            local: get::<bool>(row, "local")?,
            agent_version: get(row, "agent_version")?,
            certificate: certificate(row, "cert_fingerprint", "cert_not_after")?,
            previous_certificate: certificate(row, "prev_cert_fingerprint", "prev_cert_not_after")?,
        })
    }
}

impl SqliteNodeRepository {
    /// Inserts a pending remote node and its tags, with an optional certificate.
    async fn insert_node(
        &self,
        node: &Node,
        certificate: Option<&NodeCertificate>,
    ) -> Result<(), RepositoryError> {
        let mut tx = self.pool.begin().await.map_err(map_err)?;
        insert_node_in(&mut tx, node, certificate).await?;
        tx.commit().await.map_err(map_err)
    }
}

/// Inserts a pending remote node and its tags, with an optional certificate,
/// on `conn` (inside the caller's transaction: the enrollment repository
/// records the node with the token's redemption).
pub(super) async fn insert_node_in(
    conn: &mut SqliteConnection,
    node: &Node,
    certificate: Option<&NodeCertificate>,
) -> Result<(), RepositoryError> {
    sqlx::query(
        "INSERT INTO nodes (id, name, status, cert_fingerprint, cert_not_after, \
         last_seen_at, created_at) VALUES (?, ?, ?, ?, ?, NULL, ?)",
    )
    .bind(node.id.to_string())
    .bind(node.name.as_str())
    .bind(NodeStatus::Pending.as_str())
    .bind(certificate.map(|c| c.fingerprint.as_str()))
    .bind(certificate.map(|c| c.not_after.as_millis()))
    .bind(node.created_at.as_millis())
    .execute(&mut *conn)
    .await
    .map_err(map_err)?;
    for tag in &node.tags {
        sqlx::query("INSERT INTO node_tags (node_id, tag) VALUES (?, ?)")
            .bind(node.id.to_string())
            .bind(tag.as_str())
            .execute(&mut *conn)
            .await
            .map_err(map_err)?;
    }
    Ok(())
}

#[async_trait]
impl NodeRepository for SqliteNodeRepository {
    async fn insert(&self, node: &Node) -> Result<(), RepositoryError> {
        self.insert_node(node, None).await
    }

    async fn insert_with_certificate(
        &self,
        node: &Node,
        certificate: &NodeCertificate,
    ) -> Result<(), RepositoryError> {
        self.insert_node(node, Some(certificate)).await
    }

    async fn list(&self) -> Result<Vec<NodeRecord>, RepositoryError> {
        let rows = sqlx::query(select_nodes!("ORDER BY name"))
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?;
        let mut records = Vec::with_capacity(rows.len());
        for row in &rows {
            records.push(self.record(row).await?);
        }
        Ok(records)
    }

    async fn find_by_fingerprint(
        &self,
        fingerprint: &str,
    ) -> Result<Option<NodeRecord>, RepositoryError> {
        let rows = sqlx::query(select_nodes!(
            "WHERE cert_fingerprint = ? OR prev_cert_fingerprint = ? LIMIT 2"
        ))
        .bind(fingerprint)
        .bind(fingerprint)
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?;
        match rows.as_slice() {
            [] => Ok(None),
            [row] => Ok(Some(self.record(row).await?)),
            _ => Err(corrupt(
                "cert_fingerprint",
                "the fingerprint belongs to two nodes",
            )),
        }
    }

    async fn get(&self, id: NodeId) -> Result<Option<NodeRecord>, RepositoryError> {
        let row = sqlx::query(select_nodes!("WHERE id = ?"))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?;
        match row {
            Some(row) => Ok(Some(self.record(&row).await?)),
            None => Ok(None),
        }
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

    async fn record_version(&self, id: NodeId, version: &str) -> Result<(), RepositoryError> {
        let result = sqlx::query("UPDATE nodes SET agent_version = ? WHERE id = ?")
            .bind(version)
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        if result.rows_affected() == 0 {
            return Err(not_found("node", &id));
        }
        Ok(())
    }

    async fn reset_online(&self) -> Result<u64, RepositoryError> {
        Ok(
            sqlx::query("UPDATE nodes SET status = 'offline' WHERE status = 'online'")
                .execute(&self.pool)
                .await
                .map_err(map_err)?
                .rows_affected(),
        )
    }

    async fn revoke(&self, id: NodeId) -> Result<bool, RepositoryError> {
        let revoked = sqlx::query(
            "UPDATE nodes SET status = 'revoked' \
             WHERE id = ? AND local = 0 AND status <> 'revoked'",
        )
        .bind(id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?
        .rows_affected();
        if revoked > 0 {
            return Ok(true);
        }
        match self.get(id).await? {
            None => Err(not_found("node", &id)),
            Some(record) if record.local => Err(RepositoryError::Conflict(
                "the local node cannot be revoked".to_owned(),
            )),
            Some(_) => Ok(false),
        }
    }

    async fn renew_certificate(
        &self,
        id: NodeId,
        certificate: &NodeCertificate,
    ) -> Result<(), RepositoryError> {
        // Every `SET` expression reads the row as it was before the update.
        let renewed = sqlx::query(
            "UPDATE nodes SET \
               prev_cert_fingerprint = cert_fingerprint, \
               prev_cert_not_after = cert_not_after, \
               cert_fingerprint = ?, \
               cert_not_after = ? \
             WHERE id = ? AND local = 0 AND status <> 'revoked'",
        )
        .bind(&certificate.fingerprint)
        .bind(certificate.not_after.as_millis())
        .bind(id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?
        .rows_affected();
        if renewed > 0 {
            return Ok(());
        }
        match self.get(id).await? {
            None => Err(not_found("node", &id)),
            Some(_) => Err(RepositoryError::Conflict(
                "a local or revoked node gets no certificate".to_owned(),
            )),
        }
    }

    async fn set_tags(
        &self,
        id: NodeId,
        tags: &BTreeSet<NodeTag>,
    ) -> Result<NodeRecord, RepositoryError> {
        let mut tx = self.pool.begin().await.map_err(map_err)?;
        // A write first: the transaction holds the write lock before it reads.
        let writable =
            sqlx::query("UPDATE nodes SET status = status WHERE id = ? AND status <> 'revoked'")
                .bind(id.to_string())
                .execute(&mut *tx)
                .await
                .map_err(map_err)?
                .rows_affected();
        if writable == 0 {
            drop(tx);
            return match self.get(id).await? {
                None => Err(not_found("node", &id)),
                Some(_) => Err(RepositoryError::Conflict(
                    "the tags of a revoked node cannot change".to_owned(),
                )),
            };
        }
        sqlx::query("DELETE FROM node_tags WHERE node_id = ?")
            .bind(id.to_string())
            .execute(&mut *tx)
            .await
            .map_err(map_err)?;
        for tag in tags {
            sqlx::query("INSERT INTO node_tags (node_id, tag) VALUES (?, ?)")
                .bind(id.to_string())
                .bind(tag.as_str())
                .execute(&mut *tx)
                .await
                .map_err(map_err)?;
        }
        tx.commit().await.map_err(map_err)?;
        self.get(id).await?.ok_or_else(|| not_found("node", &id))
    }

    async fn register_local(
        &self,
        name: &NodeName,
        version: &str,
        at: Timestamp,
    ) -> Result<NodeRecord, RepositoryError> {
        let mut tx = self.pool.begin().await.map_err(map_err)?;
        let existing = sqlx::query_scalar::<_, String>("SELECT id FROM nodes WHERE local = 1")
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_err)?;
        let id = if let Some(raw) = existing {
            let id: NodeId = raw.parse().map_err(|e| corrupt("id", e))?;
            sqlx::query(
                "UPDATE nodes SET name = ?, status = 'online', last_seen_at = ?, \
                 agent_version = ? WHERE id = ?",
            )
            .bind(name.as_str())
            .bind(at.as_millis())
            .bind(version)
            .bind(id.to_string())
            .execute(&mut *tx)
            .await
            .map_err(map_err)?;
            id
        } else {
            let id = NodeId::generate();
            sqlx::query(
                "INSERT INTO nodes (id, name, status, cert_fingerprint, last_seen_at, \
                 created_at, local, agent_version) VALUES (?, ?, 'online', NULL, ?, ?, 1, ?)",
            )
            .bind(id.to_string())
            .bind(name.as_str())
            .bind(at.as_millis())
            .bind(at.as_millis())
            .bind(version)
            .execute(&mut *tx)
            .await
            .map_err(map_err)?;
            id
        };
        sqlx::query("UPDATE deployments SET node_id = ? WHERE node_id IS NULL")
            .bind(id.to_string())
            .execute(&mut *tx)
            .await
            .map_err(map_err)?;
        tx.commit().await.map_err(map_err)?;
        self.get(id).await?.ok_or_else(|| not_found("node", &id))
    }
}
