//! The enrolled identity of a remote agent (agent database, single row of
//! `identity`).

use sqlx::sqlite::SqlitePool;
use zefir_domain::NodeId;
use zefir_domain::ports::RepositoryError;

use super::rows::{get, map_err, parse};

/// Who this node is and which Control Plane it trusts, recorded at enrollment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentIdentity {
    /// The id the Control Plane assigned to this node.
    pub node_id: NodeId,
    /// The Control Plane's gRPC URL.
    pub control_plane_url: String,
    /// The pinned SHA-256 fingerprint of the internal CA certificate (hex).
    pub ca_fingerprint: String,
}

/// Stores the [`AgentIdentity`] of this node in `agent.db`.
#[derive(Debug, Clone)]
pub struct SqliteIdentityStore {
    pool: SqlitePool,
}

impl SqliteIdentityStore {
    /// Wraps a pool opened with [`super::Schema::Agent`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }

    /// The stored identity, or `None` if the node was never enrolled.
    ///
    /// # Errors
    ///
    /// Returns a [`RepositoryError`] if the database fails or the row is invalid.
    pub async fn load(&self) -> Result<Option<AgentIdentity>, RepositoryError> {
        sqlx::query("SELECT node_id, control_plane_url, ca_fingerprint FROM identity WHERE id = 1")
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .map(|row| {
                Ok(AgentIdentity {
                    node_id: parse(&row, "node_id")?,
                    control_plane_url: get(&row, "control_plane_url")?,
                    ca_fingerprint: get(&row, "ca_fingerprint")?,
                })
            })
            .transpose()
    }

    /// Stores the identity, replacing any previous one (re-enrollment).
    ///
    /// # Errors
    ///
    /// Returns a [`RepositoryError`] if the database fails.
    pub async fn save(&self, identity: &AgentIdentity) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO identity (id, node_id, control_plane_url, ca_fingerprint) \
             VALUES (1, ?, ?, ?) ON CONFLICT (id) DO UPDATE SET node_id = excluded.node_id, \
             control_plane_url = excluded.control_plane_url, \
             ca_fingerprint = excluded.ca_fingerprint",
        )
        .bind(identity.node_id.to_string())
        .bind(&identity.control_plane_url)
        .bind(&identity.ca_fingerprint)
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }
}
