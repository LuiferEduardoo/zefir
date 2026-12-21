//! SQLite implementation of the secret repository.

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::ports::{RepositoryError, SecretRepository};
use zefir_domain::{EnvKey, ProjectId, SealedSecret, Secret, SecretScope, ServiceId};

use super::rows::{corrupt, get, map_err, parse, timestamp};

/// [`SecretRepository`] backed by the Control Plane database.
///
/// Only sealed values are stored: the key id, the nonce and the ciphertext.
#[derive(Debug, Clone)]
pub struct SqliteSecretRepository {
    pool: SqlitePool,
}

impl SqliteSecretRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

/// The `(project_id, service_id)` column pair of a scope.
fn scope_columns(scope: SecretScope) -> (Option<String>, Option<String>) {
    match scope {
        SecretScope::Project(id) => (Some(id.to_string()), None),
        SecretScope::Service(id) => (None, Some(id.to_string())),
    }
}

macro_rules! select_secrets {
    ($tail:literal) => {
        concat!(
            "SELECT id, project_id, service_id, key, key_id, nonce, ciphertext, created_at, ",
            "updated_at FROM secrets ",
            $tail
        )
    };
}

macro_rules! upsert_secret {
    ($conflict:literal) => {
        concat!(
            "INSERT INTO secrets (id, project_id, service_id, key, key_id, nonce, ciphertext, ",
            "created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT ",
            $conflict,
            " DO UPDATE SET key_id = excluded.key_id, nonce = excluded.nonce, ",
            "ciphertext = excluded.ciphertext, updated_at = excluded.updated_at"
        )
    };
}

fn secret_from_row(row: &SqliteRow) -> Result<Secret, RepositoryError> {
    let project: Option<String> = get(row, "project_id")?;
    let service: Option<String> = get(row, "service_id")?;
    let scope = match (project, service) {
        (Some(p), None) => SecretScope::Project(
            p.parse::<ProjectId>()
                .map_err(|e| corrupt("project_id", e))?,
        ),
        (None, Some(s)) => SecretScope::Service(
            s.parse::<ServiceId>()
                .map_err(|e| corrupt("service_id", e))?,
        ),
        _ => return Err(corrupt("secrets", "exactly one scope column must be set")),
    };
    Ok(Secret {
        id: parse(row, "id")?,
        scope,
        key: parse::<EnvKey>(row, "key")?,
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
impl SecretRepository for SqliteSecretRepository {
    async fn upsert(&self, secret: &Secret) -> Result<(), RepositoryError> {
        let (project, service) = scope_columns(secret.scope);
        // The conflict target must name the partial unique index of the scope.
        let sql = match secret.scope {
            SecretScope::Project(_) => {
                upsert_secret!("(project_id, key) WHERE project_id IS NOT NULL")
            }
            SecretScope::Service(_) => {
                upsert_secret!("(service_id, key) WHERE service_id IS NOT NULL")
            }
        };
        sqlx::query(sql)
            .bind(secret.id.to_string())
            .bind(project)
            .bind(service)
            .bind(secret.key.as_str())
            .bind(&secret.sealed.key_id)
            .bind(&secret.sealed.nonce)
            .bind(&secret.sealed.ciphertext)
            .bind(secret.created_at.as_millis())
            .bind(secret.updated_at.as_millis())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(())
    }

    async fn get(
        &self,
        scope: SecretScope,
        key: &EnvKey,
    ) -> Result<Option<Secret>, RepositoryError> {
        let (project, service) = scope_columns(scope);
        sqlx::query(select_secrets!(
            "WHERE project_id IS ? AND service_id IS ? AND key = ?"
        ))
        .bind(project)
        .bind(service)
        .bind(key.as_str())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_err)?
        .as_ref()
        .map(secret_from_row)
        .transpose()
    }

    async fn list(&self, scope: SecretScope) -> Result<Vec<Secret>, RepositoryError> {
        let (project, service) = scope_columns(scope);
        sqlx::query(select_secrets!(
            "WHERE project_id IS ? AND service_id IS ? ORDER BY key"
        ))
        .bind(project)
        .bind(service)
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(secret_from_row)
        .collect()
    }

    async fn delete(&self, scope: SecretScope, key: &EnvKey) -> Result<bool, RepositoryError> {
        let (project, service) = scope_columns(scope);
        let result = sqlx::query(
            "DELETE FROM secrets WHERE project_id IS ? AND service_id IS ? AND key = ?",
        )
        .bind(project)
        .bind(service)
        .bind(key.as_str())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }
}
