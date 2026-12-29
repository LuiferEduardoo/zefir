//! SQLite implementations of the user, session and audit repositories (`cp.db`).

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::ports::{AuditRepository, RepositoryError, SessionRepository, UserRepository};
use zefir_domain::{
    Actor, AuditEntry, Scope, Session, SessionId, Timestamp, User, UserId, Username,
};

use super::rows::{corrupt, get, map_err, not_found, parse, timestamp};

/// [`UserRepository`] backed by the Control Plane database (`users`).
#[derive(Debug, Clone)]
pub struct SqliteUserRepository {
    pool: SqlitePool,
}

impl SqliteUserRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

macro_rules! select_users {
    ($tail:literal) => {
        concat!(
            "SELECT id, username, password_hash, role, created_at, updated_at FROM users ",
            $tail
        )
    };
}

fn user_from_row(row: &SqliteRow) -> Result<User, RepositoryError> {
    Ok(User {
        id: parse(row, "id")?,
        username: Username::new(get::<String>(row, "username")?)
            .map_err(|e| corrupt("users.username", e))?,
        password_hash: get(row, "password_hash")?,
        role: parse(row, "role")?,
        created_at: timestamp(row, "created_at")?,
        updated_at: timestamp(row, "updated_at")?,
    })
}

#[async_trait]
impl UserRepository for SqliteUserRepository {
    async fn insert(&self, user: &User) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO users (id, username, password_hash, role, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(user.id.to_string())
        .bind(user.username.as_str())
        .bind(&user.password_hash)
        .bind(user.role.as_str())
        .bind(user.created_at.as_millis())
        .bind(user.updated_at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn set_password(
        &self,
        id: UserId,
        password_hash: &str,
        at: Timestamp,
    ) -> Result<(), RepositoryError> {
        let result = sqlx::query("UPDATE users SET password_hash = ?, updated_at = ? WHERE id = ?")
            .bind(password_hash)
            .bind(at.as_millis())
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        if result.rows_affected() == 0 {
            return Err(not_found("user", &id));
        }
        Ok(())
    }

    async fn set_role(
        &self,
        id: UserId,
        role: Scope,
        at: Timestamp,
    ) -> Result<(), RepositoryError> {
        let result = sqlx::query("UPDATE users SET role = ?, updated_at = ? WHERE id = ?")
            .bind(role.as_str())
            .bind(at.as_millis())
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        if result.rows_affected() == 0 {
            return Err(not_found("user", &id));
        }
        Ok(())
    }

    async fn get(&self, id: UserId) -> Result<Option<User>, RepositoryError> {
        sqlx::query(select_users!("WHERE id = ?"))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(user_from_row)
            .transpose()
    }

    async fn find_by_username(&self, username: &Username) -> Result<Option<User>, RepositoryError> {
        sqlx::query(select_users!("WHERE username = ?"))
            .bind(username.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(user_from_row)
            .transpose()
    }

    async fn list(&self) -> Result<Vec<User>, RepositoryError> {
        sqlx::query(select_users!("ORDER BY username"))
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?
            .iter()
            .map(user_from_row)
            .collect()
    }

    async fn count(&self) -> Result<u64, RepositoryError> {
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
            .fetch_one(&self.pool)
            .await
            .map_err(map_err)?;
        u64::try_from(count).map_err(|e| corrupt("users count", e))
    }

    async fn delete(&self, id: UserId) -> Result<bool, RepositoryError> {
        // Sessions and API tokens of the user go with it (`ON DELETE CASCADE`).
        let result = sqlx::query("DELETE FROM users WHERE id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }
}

/// [`SessionRepository`] backed by the Control Plane database (`sessions`).
#[derive(Debug, Clone)]
pub struct SqliteSessionRepository {
    pool: SqlitePool,
}

impl SqliteSessionRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

macro_rules! select_sessions {
    ($tail:literal) => {
        concat!(
            "SELECT id, token_hash, user_id, csrf_token, created_at, expires_at, \
             last_seen_at, ip, user_agent FROM sessions ",
            $tail
        )
    };
}

fn session_from_row(row: &SqliteRow) -> Result<Session, RepositoryError> {
    Ok(Session {
        id: parse(row, "id")?,
        token_hash: get(row, "token_hash")?,
        user_id: parse(row, "user_id")?,
        csrf_token: get(row, "csrf_token")?,
        created_at: timestamp(row, "created_at")?,
        expires_at: timestamp(row, "expires_at")?,
        last_seen_at: timestamp(row, "last_seen_at")?,
        ip: get(row, "ip")?,
        user_agent: get(row, "user_agent")?,
    })
}

#[async_trait]
impl SessionRepository for SqliteSessionRepository {
    async fn insert(&self, session: &Session) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO sessions (id, token_hash, user_id, csrf_token, created_at, \
             expires_at, last_seen_at, ip, user_agent) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(session.id.to_string())
        .bind(&session.token_hash)
        .bind(session.user_id.to_string())
        .bind(&session.csrf_token)
        .bind(session.created_at.as_millis())
        .bind(session.expires_at.as_millis())
        .bind(session.last_seen_at.as_millis())
        .bind(session.ip.as_deref())
        .bind(session.user_agent.as_deref())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn find_by_hash(&self, hash: &[u8]) -> Result<Option<Session>, RepositoryError> {
        sqlx::query(select_sessions!("WHERE token_hash = ?"))
            .bind(hash)
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(session_from_row)
            .transpose()
    }

    async fn touch(&self, id: SessionId, at: Timestamp) -> Result<(), RepositoryError> {
        // A revoked session is not an error: the request racing its revocation
        // simply records nothing.
        sqlx::query("UPDATE sessions SET last_seen_at = ? WHERE id = ?")
            .bind(at.as_millis())
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(())
    }

    async fn list_by_user(&self, user: UserId) -> Result<Vec<Session>, RepositoryError> {
        sqlx::query(select_sessions!(
            "WHERE user_id = ? ORDER BY created_at DESC, id DESC"
        ))
        .bind(user.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(session_from_row)
        .collect()
    }

    async fn delete(&self, id: SessionId) -> Result<bool, RepositoryError> {
        let result = sqlx::query("DELETE FROM sessions WHERE id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }

    async fn delete_by_user(
        &self,
        user: UserId,
        keep: Option<SessionId>,
    ) -> Result<u64, RepositoryError> {
        let keep = keep.map(|id| id.to_string());
        let result =
            sqlx::query("DELETE FROM sessions WHERE user_id = ?1 AND (?2 IS NULL OR id <> ?2)")
                .bind(user.to_string())
                .bind(keep)
                .execute(&self.pool)
                .await
                .map_err(map_err)?;
        Ok(result.rows_affected())
    }

    /// Bounds are inclusive so that every session [`Session::is_active_at`] rejects
    /// at `now` (expired at or idle since exactly the bound) is purged.
    async fn purge(&self, now: Timestamp, idle_before: Timestamp) -> Result<u64, RepositoryError> {
        let result = sqlx::query("DELETE FROM sessions WHERE expires_at <= ? OR last_seen_at <= ?")
            .bind(now.as_millis())
            .bind(idle_before.as_millis())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected())
    }
}

/// [`AuditRepository`] backed by the Control Plane database (`audit_log`).
#[derive(Debug, Clone)]
pub struct SqliteAuditRepository {
    pool: SqlitePool,
}

impl SqliteAuditRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn audit_from_row(row: &SqliteRow) -> Result<AuditEntry, RepositoryError> {
    let status = get::<Option<i64>>(row, "status")?
        .map(|s| u16::try_from(s).map_err(|e| corrupt("audit_log.status", e)))
        .transpose()?;
    Ok(AuditEntry {
        id: get(row, "id")?,
        at: timestamp(row, "at")?,
        actor: Actor {
            kind: parse(row, "actor_kind")?,
            id: get(row, "actor_id")?,
            name: get(row, "actor_name")?,
        },
        action: get(row, "action")?,
        target: get(row, "target")?,
        ip: get(row, "ip")?,
        status,
        details: get(row, "details")?,
    })
}

#[async_trait]
impl AuditRepository for SqliteAuditRepository {
    async fn record(&self, entry: &AuditEntry) -> Result<i64, RepositoryError> {
        let result = sqlx::query(
            "INSERT INTO audit_log (actor_kind, actor_id, actor_name, action, target, ip, \
             status, details, at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(entry.actor.kind.as_str())
        .bind(entry.actor.id.as_deref())
        .bind(entry.actor.name.as_deref())
        .bind(&entry.action)
        .bind(&entry.target)
        .bind(entry.ip.as_deref())
        .bind(entry.status.map(i64::from))
        .bind(&entry.details)
        .bind(entry.at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.last_insert_rowid())
    }

    async fn list(
        &self,
        limit: usize,
        before: Option<i64>,
    ) -> Result<Vec<AuditEntry>, RepositoryError> {
        // A limit beyond `i64::MAX` cannot be represented and means "everything".
        let limit = i64::try_from(limit).unwrap_or(i64::MAX);
        sqlx::query(
            "SELECT id, actor_kind, actor_id, actor_name, action, target, ip, status, \
             details, at FROM audit_log WHERE (?1 IS NULL OR id < ?1) \
             ORDER BY id DESC LIMIT ?2",
        )
        .bind(before)
        .bind(limit)
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(audit_from_row)
        .collect()
    }
}
