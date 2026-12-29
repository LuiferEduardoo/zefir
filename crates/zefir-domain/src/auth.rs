//! Credentials and identities of the Control Plane: users, browser sessions, scoped
//! API tokens, the audit trail and the login throttling policy.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use crate::{ApiTokenId, SessionId, Timestamp, UserId, ValidationError};

/// What a credential may do. Each scope includes the ones before it
/// (`Read < Deploy < Admin`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Scope {
    /// Read everything except credentials and the audit log.
    Read,
    /// `Read` plus deployments, rollbacks and start/stop/restart.
    Deploy,
    /// Everything.
    Admin,
}

impl Scope {
    /// Every scope, lowest first.
    pub const ALL: [Self; 3] = [Self::Read, Self::Deploy, Self::Admin];

    /// The scope's name (`read`, `deploy`, `admin`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Deploy => "deploy",
            Self::Admin => "admin",
        }
    }

    /// `true` if a credential holding `self` may do what `required` allows.
    #[must_use]
    pub fn includes(self, required: Self) -> bool {
        self >= required
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Scope {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "read" => Ok(Self::Read),
            "deploy" => Ok(Self::Deploy),
            "admin" => Ok(Self::Admin),
            other => Err(ValidationError::new(
                "scope",
                other,
                "must be read, deploy or admin",
            )),
        }
    }
}

/// `true` if any scope of `held` includes `required`.
#[must_use]
pub fn scopes_allow(held: &BTreeSet<Scope>, required: Scope) -> bool {
    held.iter().any(|s| s.includes(required))
}

/// A bearer token for the Control Plane API. Only a hash of the token is stored;
/// the plaintext is shown once, when the token is created.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiToken {
    /// Identifier.
    pub id: ApiTokenId,
    /// Human-readable name (for example `github-actions`).
    pub name: String,
    /// SHA-256 of the token (tokens are 256-bit random values, so a fast hash is
    /// sufficient).
    pub token_hash: Vec<u8>,
    /// What the token may do (never empty for tokens created by Zefir).
    pub scopes: BTreeSet<Scope>,
    /// The user who created it (`None` for tokens created on the server's
    /// command line).
    pub user_id: Option<UserId>,
    /// Creation time.
    pub created_at: Timestamp,
    /// The token is rejected from this time on.
    pub expires_at: Option<Timestamp>,
    /// Last successful authentication.
    pub last_used_at: Option<Timestamp>,
}

impl ApiToken {
    /// Returns `true` if the token may be used at `now`.
    #[must_use]
    pub fn is_valid_at(&self, now: Timestamp) -> bool {
        self.expires_at.is_none_or(|expiry| now < expiry)
    }

    /// `true` if the token's scopes include `required`.
    #[must_use]
    pub fn allows(&self, required: Scope) -> bool {
        scopes_allow(&self.scopes, required)
    }
}

impl fmt::Debug for ApiToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiToken")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("scopes", &self.scopes)
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .field("last_used_at", &self.last_used_at)
            .finish_non_exhaustive()
    }
}

/// A validated login name: 1-64 characters of ASCII letters, digits, `.`, `_` and
/// `-`. Compared case-sensitively.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Username(String);

impl Username {
    /// Validates a username.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] for empty, too long or non-ASCII names.
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        if value.is_empty() || value.len() > 64 {
            return Err(ValidationError::new(
                "username",
                value,
                "must be 1-64 characters",
            ));
        }
        if !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(ValidationError::new(
                "username",
                value,
                "only letters, digits, '.', '_' and '-' are allowed",
            ));
        }
        Ok(Self(value))
    }

    /// The name.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Username {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Minimum password length.
pub const MIN_PASSWORD_LEN: usize = 12;
/// Maximum password length (bounds the cost of hashing attacker input).
pub const MAX_PASSWORD_LEN: usize = 1024;

/// Checks the password policy: [`MIN_PASSWORD_LEN`] to [`MAX_PASSWORD_LEN`]
/// characters. The value is never echoed in the error.
///
/// # Errors
///
/// Returns a [`ValidationError`] for passwords outside the bounds.
pub fn validate_password(password: &str) -> Result<(), ValidationError> {
    let len = password.chars().count();
    if !(MIN_PASSWORD_LEN..=MAX_PASSWORD_LEN).contains(&len) {
        return Err(ValidationError::new(
            "password",
            "",
            format!("must be {MIN_PASSWORD_LEN}-{MAX_PASSWORD_LEN} characters"),
        ));
    }
    Ok(())
}

/// A dashboard user.
#[derive(Clone, PartialEq, Eq)]
pub struct User {
    /// Identifier.
    pub id: UserId,
    /// Login name.
    pub username: Username,
    /// Argon2id PHC string.
    pub password_hash: String,
    /// What the user may do: their sessions hold exactly this scope, and the
    /// API tokens they own never exceed it.
    pub role: Scope,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last change (password or role).
    pub updated_at: Timestamp,
}

impl fmt::Debug for User {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("User")
            .field("id", &self.id)
            .field("username", &self.username)
            .field("role", &self.role)
            .field("created_at", &self.created_at)
            .finish_non_exhaustive()
    }
}

/// A browser session. The cookie holds a random secret; only its SHA-256
/// (`token_hash`) is stored, and `id` is a separate public identifier.
#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    /// Public identifier (listings, revocation).
    pub id: SessionId,
    /// SHA-256 of the cookie value.
    pub token_hash: Vec<u8>,
    /// The signed-in user.
    pub user_id: UserId,
    /// Anti-CSRF token bound to the session (sent back in `X-CSRF-Token`).
    pub csrf_token: String,
    /// Creation (login) time.
    pub created_at: Timestamp,
    /// Absolute expiry.
    pub expires_at: Timestamp,
    /// Last authenticated request.
    pub last_seen_at: Timestamp,
    /// Client address at login.
    pub ip: Option<String>,
    /// Client `User-Agent` at login (truncated).
    pub user_agent: Option<String>,
}

impl Session {
    /// `true` if the session may be used at `now`: before its absolute expiry and
    /// used within the last `idle` period.
    #[must_use]
    pub fn is_active_at(&self, now: Timestamp, idle: Duration) -> bool {
        now < self.expires_at && now < self.last_seen_at.saturating_add(idle)
    }
}

impl fmt::Debug for Session {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("created_at", &self.created_at)
            .field("expires_at", &self.expires_at)
            .field("last_seen_at", &self.last_seen_at)
            .finish_non_exhaustive()
    }
}

/// Who performed an audited action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActorKind {
    /// A dashboard user (session).
    User,
    /// An API token.
    Token,
    /// A signed deploy webhook.
    Webhook,
    /// The server itself or its command line.
    System,
    /// An unauthenticated client (failed logins).
    Anonymous,
}

impl ActorKind {
    /// The stored name.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Token => "token",
            Self::Webhook => "webhook",
            Self::System => "system",
            Self::Anonymous => "anonymous",
        }
    }
}

impl FromStr for ActorKind {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Ok(match s {
            "user" => Self::User,
            "token" => Self::Token,
            "webhook" => Self::Webhook,
            "system" => Self::System,
            "anonymous" => Self::Anonymous,
            other => return Err(ValidationError::new("actor kind", other, "unknown")),
        })
    }
}

/// The actor of an audit entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Actor {
    /// Kind of actor.
    pub kind: ActorKind,
    /// User, token or service id.
    pub id: Option<String>,
    /// Username, token name or `project/service`.
    pub name: Option<String>,
}

impl Actor {
    /// The server itself.
    #[must_use]
    pub fn system() -> Self {
        Self {
            kind: ActorKind::System,
            id: None,
            name: None,
        }
    }
}

/// One entry of the audit log. Never contains secret values or request bodies.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditEntry {
    /// Sequence number (assigned when recorded).
    pub id: i64,
    /// When it happened.
    pub at: Timestamp,
    /// Who did it.
    pub actor: Actor,
    /// `<resource>.<verb>`, for example `service.deploy`.
    pub action: String,
    /// What it was done to (usually the request path).
    pub target: String,
    /// Client address, if known.
    pub ip: Option<String>,
    /// HTTP status of the request, if any.
    pub status: Option<u16>,
    /// Extra non-secret details as a JSON object.
    pub details: String,
}

/// Login throttling: after [`LoginThrottle::FREE_ATTEMPTS`] consecutive failures
/// for a key (a username or a client address), each further attempt must wait a
/// delay that starts at one second and doubles per failure, capped at
/// [`LoginThrottle::MAX_DELAY`]. Pure and clock-free: callers pass `now`.
#[derive(Debug, Default)]
pub struct LoginThrottle {
    entries: HashMap<String, ThrottleEntry>,
}

#[derive(Debug, Clone, Copy)]
struct ThrottleEntry {
    failures: u32,
    last_failure: Timestamp,
    locked_until: Timestamp,
}

impl LoginThrottle {
    /// Failures allowed before delays apply.
    pub const FREE_ATTEMPTS: u32 = 5;
    /// The longest delay.
    pub const MAX_DELAY: Duration = Duration::from_mins(15);
    /// Entries untouched for this long are forgotten.
    pub const FORGET_AFTER: Duration = Duration::from_hours(24);
    /// At most this many keys are tracked (the oldest are dropped first).
    pub const MAX_KEYS: usize = 10_000;

    /// Creates an empty throttle.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// How long `key` must still wait at `now` (`None` if it may try).
    #[must_use]
    pub fn retry_after(&self, key: &str, now: Timestamp) -> Option<Duration> {
        let entry = self.entries.get(key)?;
        (now < entry.locked_until).then(|| entry.locked_until.duration_since(now))
    }

    /// Records a failed attempt for `key`.
    pub fn record_failure(&mut self, key: &str, now: Timestamp) {
        self.prune(now);
        let entry = self.entries.entry(key.to_owned()).or_insert(ThrottleEntry {
            failures: 0,
            last_failure: now,
            locked_until: now,
        });
        entry.failures = entry.failures.saturating_add(1);
        entry.last_failure = now;
        if entry.failures >= Self::FREE_ATTEMPTS {
            let exponent = (entry.failures - Self::FREE_ATTEMPTS).min(20);
            let delay = Duration::from_secs(1u64 << exponent).min(Self::MAX_DELAY);
            entry.locked_until = now.saturating_add(delay);
        }
    }

    /// Forgets the failures of `key` (after a successful login).
    pub fn record_success(&mut self, key: &str) {
        self.entries.remove(key);
    }

    /// Number of tracked keys.
    #[must_use]
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// `true` if no key is tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn prune(&mut self, now: Timestamp) {
        self.entries.retain(|_, e| {
            now < e.locked_until || now.duration_since(e.last_failure) < Self::FORGET_AFTER
        });
        if self.entries.len() >= Self::MAX_KEYS {
            let mut oldest: Vec<(String, Timestamp)> = self
                .entries
                .iter()
                .map(|(k, e)| (k.clone(), e.last_failure))
                .collect();
            oldest.sort_by_key(|(_, at)| *at);
            let excess = self.entries.len() + 1 - Self::MAX_KEYS;
            for (key, _) in oldest.into_iter().take(excess) {
                self.entries.remove(&key);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_millis(secs * 1_000)
    }

    #[test]
    fn expiry_scopes_and_redacted_debug() {
        let mut token = ApiToken {
            id: ApiTokenId::generate(),
            name: "ci".into(),
            token_hash: vec![0xab; 32],
            scopes: BTreeSet::from([Scope::Deploy]),
            user_id: None,
            created_at: Timestamp::EPOCH,
            expires_at: None,
            last_used_at: None,
        };
        assert!(token.is_valid_at(Timestamp::from_millis(i64::MAX)));
        token.expires_at = Some(Timestamp::from_millis(10));
        assert!(token.is_valid_at(Timestamp::from_millis(9)));
        assert!(!token.is_valid_at(Timestamp::from_millis(10)));
        assert!(!format!("{token:?}").contains("171, 171"));
        assert!(token.allows(Scope::Read));
        assert!(token.allows(Scope::Deploy));
        assert!(!token.allows(Scope::Admin));
        token.scopes.clear();
        assert!(!token.allows(Scope::Read), "no scope allows nothing");
    }

    #[test]
    fn scopes_parse_and_order() {
        for scope in Scope::ALL {
            assert_eq!(scope.as_str().parse::<Scope>().unwrap(), scope);
        }
        assert!("root".parse::<Scope>().is_err());
        assert!(Scope::Admin.includes(Scope::Read));
        assert!(!Scope::Read.includes(Scope::Deploy));
    }

    #[test]
    fn usernames_and_passwords_are_validated() {
        assert!(Username::new("admin").is_ok());
        assert!(Username::new("ops.team_1-a").is_ok());
        assert!(Username::new("").is_err());
        assert!(Username::new("a b").is_err());
        assert!(Username::new("é").is_err());
        assert!(Username::new("x".repeat(65)).is_err());
        assert!(validate_password("short").is_err());
        assert!(validate_password("correct horse battery").is_ok());
        let err = validate_password("hunter2").unwrap_err();
        assert!(!err.to_string().contains("hunter2"));
        assert!(validate_password(&"x".repeat(1025)).is_err());
    }

    #[test]
    fn sessions_expire_absolutely_and_when_idle() {
        let session = Session {
            id: SessionId::generate(),
            token_hash: vec![1; 32],
            user_id: UserId::generate(),
            csrf_token: "csrf".into(),
            created_at: at(0),
            expires_at: at(1_000),
            last_seen_at: at(500),
            ip: None,
            user_agent: None,
        };
        let idle = Duration::from_secs(100);
        assert!(session.is_active_at(at(599), idle));
        assert!(!session.is_active_at(at(600), idle), "idle");
        let mut fresh = session.clone();
        fresh.last_seen_at = at(990);
        assert!(!fresh.is_active_at(at(1_000), idle), "absolute");
        assert!(!format!("{session:?}").contains("csrf"));
    }

    #[test]
    fn throttle_allows_free_attempts_then_backs_off_exponentially() {
        let mut throttle = LoginThrottle::new();
        for i in 0..4 {
            throttle.record_failure("admin", at(i));
            assert_eq!(throttle.retry_after("admin", at(i)), None);
        }
        throttle.record_failure("admin", at(10));
        assert_eq!(
            throttle.retry_after("admin", at(10)),
            Some(Duration::from_secs(1))
        );
        assert_eq!(throttle.retry_after("admin", at(11)), None);
        throttle.record_failure("admin", at(11));
        assert_eq!(
            throttle.retry_after("admin", at(11)),
            Some(Duration::from_secs(2))
        );
        throttle.record_failure("admin", at(20));
        assert_eq!(
            throttle.retry_after("admin", at(20)),
            Some(Duration::from_secs(4))
        );
        assert_eq!(throttle.retry_after("other", at(20)), None);
        throttle.record_success("admin");
        assert_eq!(throttle.retry_after("admin", at(20)), None);
    }

    #[test]
    fn throttle_delay_is_capped_and_old_entries_are_forgotten() {
        let mut throttle = LoginThrottle::new();
        for i in 0..60 {
            throttle.record_failure("ip:1", at(i));
        }
        assert_eq!(
            throttle.retry_after("ip:1", at(59)),
            Some(LoginThrottle::MAX_DELAY)
        );
        throttle.record_failure("ip:2", at(3 * 86_400));
        assert_eq!(throttle.len(), 1, "ip:1 was forgotten");
    }
}
