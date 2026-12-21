-- Dashboard sessions, a richer audit log and scoped API tokens (M5).

-- Browser sessions (server-side store). The cookie holds a random secret; only its
-- SHA-256 is stored. Signing a user out everywhere is a delete by `user_id`, and
-- deleting a user revokes its sessions in cascade.
CREATE TABLE sessions (
    id           TEXT    PRIMARY KEY NOT NULL,
    token_hash   BLOB    NOT NULL UNIQUE,         -- SHA-256 of the cookie value
    user_id      TEXT    NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    csrf_token   TEXT    NOT NULL,
    created_at   INTEGER NOT NULL,
    expires_at   INTEGER NOT NULL,                -- absolute expiry
    last_seen_at INTEGER NOT NULL,                -- idle expiry is computed from it
    ip           TEXT,
    user_agent   TEXT
) STRICT;

-- Listing and revoking a user's sessions, newest first.
CREATE INDEX sessions_user ON sessions (user_id, created_at DESC);
-- Purging expired and idle sessions.
CREATE INDEX sessions_expires ON sessions (expires_at);
CREATE INDEX sessions_last_seen ON sessions (last_seen_at);

-- The audit log gains the actor's display name, the client address and the HTTP
-- status, and accepts anonymous actors (failed logins). SQLite cannot alter a
-- CHECK constraint, so the table is rebuilt; existing rows keep their ids, which
-- are the pagination cursor. Nothing references `audit_log`, so dropping it is safe.
CREATE TABLE audit_log_new (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    actor_kind TEXT    NOT NULL
                       CHECK (actor_kind IN ('user', 'token', 'webhook', 'system', 'anonymous')),
    actor_id   TEXT,
    actor_name TEXT,                               -- username, token name or project/service
    action     TEXT    NOT NULL,
    target     TEXT    NOT NULL DEFAULT '',
    ip         TEXT,
    status     INTEGER CHECK (status BETWEEN 100 AND 599),
    details    TEXT    NOT NULL DEFAULT '{}',      -- JSON, never secret values
    at         INTEGER NOT NULL
) STRICT;

INSERT INTO audit_log_new (id, actor_kind, actor_id, action, target, details, at)
    SELECT id, actor_kind, actor_id, action, target, details, at FROM audit_log;

DROP TABLE audit_log;
ALTER TABLE audit_log_new RENAME TO audit_log;

-- Listing pages newest first walks the primary key (`id DESC`); this index serves
-- time-based queries and retention.
CREATE INDEX audit_log_at ON audit_log (at DESC);

-- Tokens created before scopes existed keep full access.
UPDATE api_tokens SET scopes = '["admin"]' WHERE trim(scopes) IN ('', '[]');
