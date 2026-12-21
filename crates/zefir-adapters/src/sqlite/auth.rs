//! SQLite implementations of the API token and webhook repositories (`cp.db`).

use std::collections::BTreeSet;

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::ports::{ApiTokenRepository, RepositoryError, WebhookRepository};
use zefir_domain::{ApiToken, ApiTokenId, Scope, SealedSecret, ServiceId, Timestamp, UserId};

use super::rows::{get, map_err, parse, timestamp};

/// [`ApiTokenRepository`] backed by the Control Plane database (`api_tokens`).
#[derive(Debug, Clone)]
pub struct SqliteApiTokenRepository {
    pool: SqlitePool,
}

impl SqliteApiTokenRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

macro_rules! select_tokens {
    ($tail:literal) => {
        concat!(
            "SELECT id, name, token_hash, scopes, user_id, created_at, expires_at, last_used_at \
             FROM api_tokens ",
            $tail
        )
    };
}

fn scopes_from_json(raw: &str) -> Result<BTreeSet<Scope>, RepositoryError> {
    let names: Vec<String> = serde_json::from_str(raw)
        .map_err(|e| RepositoryError::Corrupt(format!("api_tokens.scopes: {e}")))?;
    names
        .iter()
        .map(|n| {
            n.parse::<Scope>()
                .map_err(|e| RepositoryError::Corrupt(format!("api_tokens.scopes: {e}")))
        })
        .collect()
}

fn scopes_to_json(scopes: &BTreeSet<Scope>) -> String {
    let names: Vec<&str> = scopes.iter().map(|s| s.as_str()).collect();
    serde_json::Value::from(names).to_string()
}

fn token_from_row(row: &SqliteRow) -> Result<ApiToken, RepositoryError> {
    Ok(ApiToken {
        id: parse(row, "id")?,
        name: get(row, "name")?,
        token_hash: get(row, "token_hash")?,
        scopes: scopes_from_json(&get::<String>(row, "scopes")?)?,
        user_id: get::<Option<String>>(row, "user_id")?
            .map(|id| id.parse::<UserId>())
            .transpose()
            .map_err(|e| RepositoryError::Corrupt(format!("api_tokens.user_id: {e}")))?,
        created_at: timestamp(row, "created_at")?,
        expires_at: get::<Option<i64>>(row, "expires_at")?.map(Timestamp::from_millis),
        last_used_at: get::<Option<i64>>(row, "last_used_at")?.map(Timestamp::from_millis),
    })
}

#[async_trait]
impl ApiTokenRepository for SqliteApiTokenRepository {
    async fn insert(&self, token: &ApiToken) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO api_tokens (id, name, token_hash, scopes, user_id, created_at, \
             expires_at, last_used_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(token.id.to_string())
        .bind(&token.name)
        .bind(&token.token_hash)
        .bind(scopes_to_json(&token.scopes))
        .bind(token.user_id.map(|id| id.to_string()))
        .bind(token.created_at.as_millis())
        .bind(token.expires_at.map(Timestamp::as_millis))
        .bind(token.last_used_at.map(Timestamp::as_millis))
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn find_by_hash(&self, hash: &[u8]) -> Result<Option<ApiToken>, RepositoryError> {
        sqlx::query(select_tokens!("WHERE token_hash = ?"))
            .bind(hash)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(token_from_row)
            .transpose()
    }

    async fn touch(&self, id: ApiTokenId, at: Timestamp) -> Result<(), RepositoryError> {
        sqlx::query("UPDATE api_tokens SET last_used_at = ? WHERE id = ?")
            .bind(at.as_millis())
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(())
    }

    async fn list(&self) -> Result<Vec<ApiToken>, RepositoryError> {
        sqlx::query(select_tokens!("ORDER BY name, created_at"))
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?
            .iter()
            .map(token_from_row)
            .collect()
    }

    async fn delete(&self, id: ApiTokenId) -> Result<bool, RepositoryError> {
        let result = sqlx::query("DELETE FROM api_tokens WHERE id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }

    async fn delete_by_user(&self, user: UserId) -> Result<u64, RepositoryError> {
        let result = sqlx::query("DELETE FROM api_tokens WHERE user_id = ?")
            .bind(user.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected())
    }
}

/// [`WebhookRepository`] backed by the Control Plane database
/// (`service_webhooks`, `webhook_nonces`).
#[derive(Debug, Clone)]
pub struct SqliteWebhookRepository {
    pool: SqlitePool,
}

impl SqliteWebhookRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

#[async_trait]
impl WebhookRepository for SqliteWebhookRepository {
    async fn set_secret(
        &self,
        service: ServiceId,
        sealed: &SealedSecret,
        at: Timestamp,
    ) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO service_webhooks (service_id, key_id, nonce, ciphertext, created_at, \
             updated_at) VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT (service_id) DO UPDATE SET \
             key_id = excluded.key_id, nonce = excluded.nonce, \
             ciphertext = excluded.ciphertext, updated_at = excluded.updated_at",
        )
        .bind(service.to_string())
        .bind(&sealed.key_id)
        .bind(&sealed.nonce)
        .bind(&sealed.ciphertext)
        .bind(at.as_millis())
        .bind(at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn secret(&self, service: ServiceId) -> Result<Option<SealedSecret>, RepositoryError> {
        sqlx::query("SELECT key_id, nonce, ciphertext FROM service_webhooks WHERE service_id = ?")
            .bind(service.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .map(|row| {
                Ok(SealedSecret {
                    key_id: get(&row, "key_id")?,
                    nonce: get(&row, "nonce")?,
                    ciphertext: get(&row, "ciphertext")?,
                })
            })
            .transpose()
    }

    async fn record_nonce(
        &self,
        nonce: &str,
        service: ServiceId,
        at: Timestamp,
    ) -> Result<bool, RepositoryError> {
        let result = sqlx::query(
            "INSERT INTO webhook_nonces (nonce, service_id, received_at) VALUES (?, ?, ?) \
             ON CONFLICT (nonce) DO NOTHING",
        )
        .bind(nonce)
        .bind(service.to_string())
        .bind(at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected() == 1)
    }

    async fn purge_nonces(&self, before: Timestamp) -> Result<u64, RepositoryError> {
        let result = sqlx::query("DELETE FROM webhook_nonces WHERE received_at < ?")
            .bind(before.as_millis())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected())
    }
}
