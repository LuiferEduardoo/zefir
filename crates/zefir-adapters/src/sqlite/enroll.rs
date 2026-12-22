//! SQLite repository of node enrollment tokens (`cp.db`: `enroll_tokens`).
//! Only token hashes are stored.

use std::collections::BTreeSet;

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::ports::{EnrollTokenRepository, RepositoryError};
use zefir_domain::{
    EnrollToken, EnrollTokenId, Node, NodeCertificate, NodeName, NodeTag, Timestamp,
};

use super::nodes::insert_node_in;
use super::rows::{corrupt, get, map_err, parse, timestamp};

/// [`EnrollTokenRepository`] backed by the Control Plane database.
///
/// [`EnrollTokenRepository::redeem`] marks the token used with a conditional
/// `UPDATE` (unused and unexpired at the redemption time) and inserts the node
/// in the same transaction, so two concurrent redemptions of one token enroll
/// one node.
#[derive(Debug, Clone)]
pub struct SqliteEnrollTokenRepository {
    pool: SqlitePool,
}

impl SqliteEnrollTokenRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

macro_rules! select_tokens {
    ($tail:literal) => {
        concat!(
            "SELECT id, token_hash, node_name, tags, created_by, created_at, expires_at, ",
            "used_at, node_id FROM enroll_tokens ",
            $tail
        )
    };
}

fn tags_to_json(tags: &BTreeSet<NodeTag>) -> Result<String, RepositoryError> {
    serde_json::to_string(&tags.iter().map(NodeTag::as_str).collect::<Vec<_>>())
        .map_err(|e| corrupt("enroll_tokens.tags", e))
}

fn tags_from_json(raw: &str) -> Result<BTreeSet<NodeTag>, RepositoryError> {
    let names: Vec<String> =
        serde_json::from_str(raw).map_err(|e| corrupt("enroll_tokens.tags", e))?;
    names
        .into_iter()
        .map(|name| NodeTag::new(name).map_err(|e| corrupt("enroll_tokens.tags", e)))
        .collect()
}

fn optional<T>(row: &SqliteRow, column: &str) -> Result<Option<T>, RepositoryError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    get::<Option<String>>(row, column)?
        .map(|raw| raw.parse().map_err(|e| corrupt(column, e)))
        .transpose()
}

fn token_from_row(row: &SqliteRow) -> Result<EnrollToken, RepositoryError> {
    Ok(EnrollToken {
        id: parse(row, "id")?,
        token_hash: get(row, "token_hash")?,
        node_name: optional(row, "node_name")?,
        tags: tags_from_json(&get::<String>(row, "tags")?)?,
        created_by: optional(row, "created_by")?,
        created_at: timestamp(row, "created_at")?,
        expires_at: timestamp(row, "expires_at")?,
        used_at: get::<Option<i64>>(row, "used_at")?.map(Timestamp::from_millis),
        node_id: optional(row, "node_id")?,
    })
}

#[async_trait]
impl EnrollTokenRepository for SqliteEnrollTokenRepository {
    async fn insert(&self, token: &EnrollToken) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO enroll_tokens (id, token_hash, node_name, tags, created_by, \
             created_at, expires_at, used_at, node_id) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(token.id.to_string())
        .bind(&token.token_hash)
        .bind(token.node_name.as_ref().map(NodeName::as_str))
        .bind(tags_to_json(&token.tags)?)
        .bind(token.created_by.map(|id| id.to_string()))
        .bind(token.created_at.as_millis())
        .bind(token.expires_at.as_millis())
        .bind(token.used_at.map(Timestamp::as_millis))
        .bind(token.node_id.map(|id| id.to_string()))
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn find_by_hash(&self, hash: &[u8]) -> Result<Option<EnrollToken>, RepositoryError> {
        sqlx::query(select_tokens!("WHERE token_hash = ?"))
            .bind(hash)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(token_from_row)
            .transpose()
    }

    async fn list(&self) -> Result<Vec<EnrollToken>, RepositoryError> {
        sqlx::query(select_tokens!("ORDER BY created_at DESC, id DESC"))
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?
            .iter()
            .map(token_from_row)
            .collect()
    }

    async fn redeem(
        &self,
        id: EnrollTokenId,
        node: &Node,
        certificate: &NodeCertificate,
        at: Timestamp,
    ) -> Result<(), RepositoryError> {
        let mut tx = self.pool.begin().await.map_err(map_err)?;
        // The node first: `enroll_tokens.node_id` references it. Its INSERT is
        // the transaction's first statement, so the write lock is taken
        // before anything is read: a concurrent redemption of the same token
        // waits (busy timeout), then its conditional UPDATE matches no row.
        insert_node_in(&mut tx, node, Some(certificate)).await?;
        let marked = sqlx::query(
            "UPDATE enroll_tokens SET used_at = ?, node_id = ? \
             WHERE id = ? AND used_at IS NULL AND expires_at > ?",
        )
        .bind(at.as_millis())
        .bind(node.id.to_string())
        .bind(id.to_string())
        .bind(at.as_millis())
        .execute(&mut *tx)
        .await
        .map_err(map_err)?
        .rows_affected();
        if marked == 0 {
            // Dropping the transaction rolls the node back.
            return Err(RepositoryError::Conflict(
                "the enrollment token is unknown, expired or already used".to_owned(),
            ));
        }
        tx.commit().await.map_err(map_err)
    }

    async fn delete_unused(&self, id: EnrollTokenId) -> Result<bool, RepositoryError> {
        Ok(
            sqlx::query("DELETE FROM enroll_tokens WHERE id = ? AND used_at IS NULL")
                .bind(id.to_string())
                .execute(&self.pool)
                .await
                .map_err(map_err)?
                .rows_affected()
                > 0,
        )
    }

    async fn delete_expired(&self, before: Timestamp) -> Result<u64, RepositoryError> {
        Ok(
            sqlx::query("DELETE FROM enroll_tokens WHERE used_at IS NULL AND expires_at <= ?")
                .bind(before.as_millis())
                .execute(&self.pool)
                .await
                .map_err(map_err)?
                .rows_affected(),
        )
    }
}
