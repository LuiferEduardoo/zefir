//! Dashboard users and sessions: first-run setup, login (with throttling),
//! logout, session listing and revocation, and user creation.

use std::time::Duration;

use subtle::ConstantTimeEq as _;
use tracing::{info, warn};
use zefir_domain::{
    Scope, SecretValue, Session, SessionId, Timestamp, User, UserId, Username, validate_password,
};
use zeroize::Zeroizing;

use super::{AppError, ControlPlane, Principal};
use crate::tokens::{generate_secret, hash_token};

/// The longest `User-Agent` kept with a session.
const MAX_USER_AGENT: usize = 256;
/// The longest username used as a throttling key (longer input is truncated, so
/// an attacker cannot grow the throttle's memory with huge names).
const MAX_THROTTLE_KEY: usize = 64;

/// Where a request comes from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ClientInfo {
    /// Client address (the TCP peer, or the proxy's `X-Forwarded-For` on the
    /// proxy listener).
    pub ip: Option<String>,
    /// `User-Agent` header.
    pub user_agent: Option<String>,
}

/// Where the first-run setup token is handed to the operator (the server's
/// `<data_dir>/setup-token` file, [`crate::setup_token::SetupTokenFile`]).
/// The token is never logged.
pub trait SetupTokenSink: Send + Sync {
    /// Makes `token` readable by the operator, replacing any previous one.
    ///
    /// # Errors
    ///
    /// Why it could not be published.
    fn publish(&self, token: &str) -> Result<(), String>;

    /// Removes the published token, if any.
    ///
    /// # Errors
    ///
    /// Why it could not be removed.
    fn clear(&self) -> Result<(), String>;
}

/// A new session: the stored session, its user and the cookie value, which is
/// never stored and is only sent back in `Set-Cookie`.
#[derive(Debug)]
pub struct SessionGrant {
    /// The signed-in user.
    pub user: User,
    /// The session.
    pub session: Session,
    /// The cookie value (256 random bits).
    pub cookie: Zeroizing<String>,
}

fn random_secret() -> Result<Zeroizing<String>, AppError> {
    generate_secret().map_err(|e| AppError::Internal(e.to_string()))
}

fn throttle_keys(username: &str, client: &ClientInfo) -> Vec<String> {
    let name: String = username.chars().take(MAX_THROTTLE_KEY).collect();
    let mut keys = vec![format!("user:{name}")];
    if let Some(ip) = &client.ip {
        keys.push(format!("ip:{ip}"));
    }
    keys
}

fn before(now: Timestamp, period: Duration) -> Timestamp {
    let millis = i64::try_from(period.as_millis()).unwrap_or(i64::MAX);
    Timestamp::from_millis(now.as_millis().saturating_sub(millis))
}

impl ControlPlane {
    /// `true` while no user exists (the dashboard then asks for the setup token).
    ///
    /// # Errors
    ///
    /// `Internal` storage failure.
    pub async fn setup_required(&self) -> Result<bool, AppError> {
        Ok(self.repos.users.count().await? == 0)
    }

    /// If no user exists, generates the one-time setup token (replacing any
    /// previous one), publishes it through the [`SetupTokenSink`] and returns
    /// it. It is valid until a user exists or the process restarts. When a user
    /// exists, a previously published token is cleared instead.
    ///
    /// # Errors
    ///
    /// `Internal` storage, RNG or publishing failure.
    pub async fn issue_setup_token(&self) -> Result<Option<Zeroizing<String>>, AppError> {
        if !self.setup_required().await? {
            self.clear_setup_token();
            return Ok(None);
        }
        let token = random_secret()?;
        if let Some(sink) = &self.setup_sink {
            sink.publish(&token).map_err(AppError::Internal)?;
        }
        *self
            .setup_token
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(token.clone());
        Ok(Some(token))
    }

    /// Forgets the setup token and clears the published one (a failure is
    /// logged: the token no longer works once a user exists).
    fn clear_setup_token(&self) {
        *self
            .setup_token
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
        if let Some(sink) = &self.setup_sink
            && let Err(err) = sink.clear()
        {
            warn!(error = %err, "cannot remove the published setup token");
        }
    }

    /// Creates the first user with the setup token and signs it in.
    ///
    /// # Errors
    ///
    /// `Conflict` once a user exists, `Unauthorized` for a wrong (or no) setup
    /// token, `Invalid` username or password.
    pub async fn setup(
        &self,
        setup_token: &str,
        username: &str,
        password: SecretValue,
        client: ClientInfo,
    ) -> Result<SessionGrant, AppError> {
        let _serialized = self.setup_lock.lock().await;
        if !self.setup_required().await? {
            return Err(AppError::Conflict("setup is already done".to_owned()));
        }
        let valid = self
            .setup_token
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .is_some_and(|expected| {
                bool::from(expected.as_bytes().ct_eq(setup_token.trim().as_bytes()))
            });
        if !valid {
            return Err(AppError::Unauthorized("bad setup token".to_owned()));
        }
        let user = self.create_user(username, password, Scope::Admin).await?;
        info!(user = %user.username, "first user created by setup");
        self.start_session(user, client).await
    }

    /// Creates a user with `role`. The first user must be an administrator:
    /// setup is over once a user exists, so nobody could promote them.
    ///
    /// # Errors
    ///
    /// `Invalid` username or password, `Conflict` if the name is taken or the
    /// first user would not be an administrator.
    pub async fn create_user(
        &self,
        username: &str,
        password: SecretValue,
        role: Scope,
    ) -> Result<User, AppError> {
        let username = Username::new(username)?;
        let text = std::str::from_utf8(password.expose()).map_err(|_| {
            zefir_domain::ValidationError::new("password", "", "must be valid UTF-8")
        })?;
        validate_password(text)?;
        if role != Scope::Admin && self.setup_required().await? {
            return Err(AppError::Conflict(
                "the first user must be an administrator".to_owned(),
            ));
        }
        let password_hash = self.hash_password(password).await?;
        let now = self.clock.now();
        let user = User {
            id: UserId::generate(),
            username,
            password_hash,
            role,
            created_at: now,
            updated_at: now,
        };
        self.repos.users.insert(&user).await?;
        info!(user = %user.username, %role, "user created");
        // A user exists: the setup token is useless from now on.
        self.clear_setup_token();
        Ok(user)
    }

    /// Checks a username and password and opens a session.
    ///
    /// After [`zefir_domain::LoginThrottle::FREE_ATTEMPTS`] consecutive failures
    /// for the username or the client address, attempts are refused without
    /// checking the password until the backoff delay has passed. A success
    /// resets the username's counter.
    ///
    /// # Errors
    ///
    /// `TooManyRequests` while throttled, `Unauthorized` for bad credentials.
    pub async fn login(
        &self,
        username: &str,
        password: SecretValue,
        client: ClientInfo,
    ) -> Result<SessionGrant, AppError> {
        let keys = throttle_keys(username, &client);
        let wait = {
            let throttle = self
                .throttle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = self.clock.now();
            keys.iter()
                .filter_map(|key| throttle.retry_after(key, now))
                .max()
        };
        if let Some(wait) = wait {
            warn!(ip = ?client.ip, "login throttled");
            return Err(AppError::TooManyRequests(wait));
        }

        let user = match Username::new(username) {
            Ok(name) => self.repos.users.find_by_username(&name).await?,
            Err(_) => None,
        };
        // Unknown users still cost one verification, so timing does not reveal
        // which usernames exist.
        let hash = match &user {
            Some(user) => user.password_hash.clone(),
            None => self.dummy_hash().await?.clone(),
        };
        let matches = self.verify_password(password, hash).await?;

        let user = user.filter(|_| matches);
        {
            let now = self.clock.now();
            let mut throttle = self
                .throttle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if user.is_some() {
                throttle.record_success(&keys[0]);
            } else {
                for key in &keys {
                    throttle.record_failure(key, now);
                }
            }
        }
        let user = user.ok_or_else(|| AppError::Unauthorized("bad credentials".to_owned()))?;
        info!(user = %user.username, ip = ?client.ip, "login");
        self.start_session(user, client).await
    }

    /// Every user, by name.
    ///
    /// # Errors
    ///
    /// `Internal` storage failure.
    pub async fn users(&self) -> Result<Vec<User>, AppError> {
        Ok(self.repos.users.list().await?)
    }

    /// `Conflict` if `user` is the only administrator. The caller holds
    /// `roles_lock` until it has made the change this guards.
    async fn keep_an_admin(&self, user: &User) -> Result<(), AppError> {
        let another = self
            .repos
            .users
            .list()
            .await?
            .iter()
            .any(|u| u.id != user.id && u.role == Scope::Admin);
        if user.role == Scope::Admin && !another {
            return Err(AppError::Conflict(
                "at least one administrator must remain".to_owned(),
            ));
        }
        Ok(())
    }

    /// Changes a user's role; it applies from their next request, to their
    /// sessions and to the API tokens they own. `by` cannot change their own
    /// role, and one administrator always remains.
    ///
    /// # Errors
    ///
    /// `NotFound` user, `Conflict` for oneself or the last administrator.
    pub async fn set_user_role(
        &self,
        by: &Principal,
        id: UserId,
        role: Scope,
    ) -> Result<User, AppError> {
        let _serialized = self.roles_lock.lock().await;
        let user = self
            .repos
            .users
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("user `{id}`")))?;
        if by.user_id() == Some(id) {
            return Err(AppError::Conflict(
                "you cannot change your own role".to_owned(),
            ));
        }
        if role == user.role {
            return Ok(user);
        }
        self.keep_an_admin(&user).await?;
        let now = self.clock.now();
        self.repos.users.set_role(id, role, now).await?;
        info!(user = %user.username, from = %user.role, to = %role, "user role changed");
        Ok(User {
            role,
            updated_at: now,
            ..user
        })
    }

    /// Deletes a user with their sessions and API tokens. `by` cannot delete
    /// itself, and one administrator always remains.
    ///
    /// # Errors
    ///
    /// `NotFound` user, `Conflict` for oneself or the last administrator.
    pub async fn delete_user(&self, by: &Principal, id: UserId) -> Result<(), AppError> {
        let _serialized = self.roles_lock.lock().await;
        let user = self
            .repos
            .users
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("user `{id}`")))?;
        if by.user_id() == Some(id) {
            return Err(AppError::Conflict("you cannot delete yourself".to_owned()));
        }
        self.keep_an_admin(&user).await?;
        let sessions = self.repos.sessions.delete_by_user(id, None).await?;
        let tokens = self.repos.tokens.delete_by_user(id).await?;
        self.repos.users.delete(id).await?;
        info!(user = %user.username, sessions, tokens, "user deleted");
        Ok(())
    }

    /// Changes the password of the session's user after checking the current one,
    /// and revokes the user's other sessions. Failures count towards the login
    /// throttle of the username.
    ///
    /// # Errors
    ///
    /// `TooManyRequests` while throttled, `Invalid` wrong current password or
    /// new password outside the policy.
    pub async fn change_password(
        &self,
        user: &User,
        session: SessionId,
        current: SecretValue,
        new: SecretValue,
    ) -> Result<(), AppError> {
        let key = throttle_keys(user.username.as_str(), &ClientInfo::default()).remove(0);
        let wait = self
            .throttle
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .retry_after(&key, self.clock.now());
        if let Some(wait) = wait {
            return Err(AppError::TooManyRequests(wait));
        }
        // Reload the hash: it may have changed since the session was loaded.
        let stored = self
            .repos
            .users
            .get(user.id)
            .await?
            .ok_or_else(|| AppError::Unauthorized("deleted user".to_owned()))?;
        if !self.verify_password(current, stored.password_hash).await? {
            self.throttle
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .record_failure(&key, self.clock.now());
            return Err(zefir_domain::ValidationError::new(
                "current_password",
                "",
                "does not match",
            )
            .into());
        }
        let text = std::str::from_utf8(new.expose()).map_err(|_| {
            zefir_domain::ValidationError::new("password", "", "must be valid UTF-8")
        })?;
        validate_password(text)?;
        let hash = self.hash_password(new).await?;
        self.repos
            .users
            .set_password(user.id, &hash, self.clock.now())
            .await?;
        let revoked = self
            .repos
            .sessions
            .delete_by_user(user.id, Some(session))
            .await?;
        info!(user = %user.username, revoked, "password changed");
        Ok(())
    }

    /// Revokes a session (logout).
    ///
    /// # Errors
    ///
    /// `Internal` storage failure.
    pub async fn logout(&self, session: SessionId) -> Result<(), AppError> {
        self.repos.sessions.delete(session).await?;
        Ok(())
    }

    /// The active sessions of a user, most recent first.
    ///
    /// # Errors
    ///
    /// `Internal` storage failure.
    pub async fn sessions_of(&self, user: UserId) -> Result<Vec<Session>, AppError> {
        let now = self.clock.now();
        let idle = self.options.auth.session_idle;
        Ok(self
            .repos
            .sessions
            .list_by_user(user)
            .await?
            .into_iter()
            .filter(|s| s.is_active_at(now, idle))
            .collect())
    }

    /// Revokes one of `user`'s sessions.
    ///
    /// # Errors
    ///
    /// `NotFound` if `user` has no such session.
    pub async fn revoke_session(&self, user: UserId, id: SessionId) -> Result<(), AppError> {
        let owned = self
            .repos
            .sessions
            .list_by_user(user)
            .await?
            .iter()
            .any(|s| s.id == id);
        if !owned || !self.repos.sessions.delete(id).await? {
            return Err(AppError::NotFound(format!("session `{id}`")));
        }
        Ok(())
    }

    /// Deletes expired and idle sessions; returns how many.
    ///
    /// # Errors
    ///
    /// `Internal` storage failure.
    pub async fn purge_sessions(&self) -> Result<u64, AppError> {
        let now = self.clock.now();
        let idle_before = before(now, self.options.auth.session_idle);
        Ok(self.repos.sessions.purge(now, idle_before).await?)
    }

    async fn start_session(
        &self,
        user: User,
        client: ClientInfo,
    ) -> Result<SessionGrant, AppError> {
        let cookie = random_secret()?;
        let csrf = random_secret()?;
        let now = self.clock.now();
        let session = Session {
            id: SessionId::generate(),
            token_hash: hash_token(&cookie),
            user_id: user.id,
            csrf_token: csrf.to_string(),
            created_at: now,
            expires_at: now.saturating_add(self.options.auth.session_ttl),
            last_seen_at: now,
            ip: client.ip,
            user_agent: client
                .user_agent
                .map(|ua| ua.chars().take(MAX_USER_AGENT).collect()),
        };
        self.repos.sessions.insert(&session).await?;
        Ok(SessionGrant {
            user,
            session,
            cookie,
        })
    }

    async fn dummy_hash(&self) -> Result<&String, AppError> {
        self.dummy_hash
            .get_or_try_init(|| async {
                let secret = random_secret()?;
                self.hash_password(SecretValue::new(secret.as_bytes()))
                    .await
            })
            .await
    }

    /// Hashes a password on the blocking pool (Argon2id is CPU- and
    /// memory-bound), at most `PASSWORD_SLOTS` at once.
    pub(super) async fn hash_password(&self, password: SecretValue) -> Result<String, AppError> {
        let _slot = self
            .password_slots
            .acquire()
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let hasher = self.hasher.clone();
        tokio::task::spawn_blocking(move || hasher.hash(&password))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?
            .map_err(AppError::from)
    }

    /// Verifies a password on the blocking pool, like [`Self::hash_password`].
    pub(super) async fn verify_password(
        &self,
        password: SecretValue,
        hash: String,
    ) -> Result<bool, AppError> {
        let _slot = self
            .password_slots
            .acquire()
            .await
            .map_err(|e| AppError::Internal(e.to_string()))?;
        let hasher = self.hasher.clone();
        tokio::task::spawn_blocking(move || hasher.verify(&password, &hash))
            .await
            .map_err(|e| AppError::Internal(e.to_string()))
    }
}
