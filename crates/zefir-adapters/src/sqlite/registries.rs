//! SQLite implementation of the registry credential repository.

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::ports::{RegistryCredentialRepository, RepositoryError};
use zefir_domain::{RegistryCredential, RegistryHost, SealedSecret};

use super::rows::{get, map_err, parse, timestamp};

/// [`RegistryCredentialRepository`] backed by the Control Plane database.
///
/// Only the sealed password is stored: the key id, the nonce and the
/// ciphertext.
#[derive(Debug, Clone)]
pub struct SqliteRegistryCredentialRepository {
    pool: SqlitePool,
}

impl SqliteRegistryCredentialRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

macro_rules! select_credentials {
    ($tail:literal) => {
        concat!(
            "SELECT id, host, username, key_id, nonce, ciphertext, created_at, updated_at ",
            "FROM registry_credentials ",
            $tail
        )
    };
}

fn credential_from_row(row: &SqliteRow) -> Result<RegistryCredential, RepositoryError> {
    Ok(RegistryCredential {
        id: parse(row, "id")?,
        host: parse::<RegistryHost>(row, "host")?,
        username: get(row, "username")?,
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
impl RegistryCredentialRepository for SqliteRegistryCredentialRepository {
    async fn upsert(&self, credential: &RegistryCredential) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO registry_credentials (id, host, username, key_id, nonce, ciphertext, \
             created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT (host) DO \
             UPDATE SET username = excluded.username, key_id = excluded.key_id, \
             nonce = excluded.nonce, ciphertext = excluded.ciphertext, \
             updated_at = excluded.updated_at",
        )
        .bind(credential.id.to_string())
        .bind(credential.host.as_str())
        .bind(&credential.username)
        .bind(&credential.sealed.key_id)
        .bind(&credential.sealed.nonce)
        .bind(&credential.sealed.ciphertext)
        .bind(credential.created_at.as_millis())
        .bind(credential.updated_at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn get(
        &self,
        host: &RegistryHost,
    ) -> Result<Option<RegistryCredential>, RepositoryError> {
        sqlx::query(select_credentials!("WHERE host = ?"))
            .bind(host.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(credential_from_row)
            .transpose()
    }

    async fn list(&self) -> Result<Vec<RegistryCredential>, RepositoryError> {
        sqlx::query(select_credentials!("ORDER BY host"))
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?
            .iter()
            .map(credential_from_row)
            .collect()
    }

    async fn delete(&self, host: &RegistryHost) -> Result<bool, RepositoryError> {
        let result = sqlx::query("DELETE FROM registry_credentials WHERE host = ?")
            .bind(host.as_str())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }
}
