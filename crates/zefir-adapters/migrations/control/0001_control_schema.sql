-- Control Plane schema (cp.db).
--
-- Conventions:
--   * ids are UUID text, timestamps are INTEGER Unix milliseconds (UTC);
--   * enum-like columns carry CHECK constraints matching the domain's `as_str()`;
--   * booleans are INTEGER 0/1;
--   * secret material is only ever stored encrypted (nonce + ciphertext BLOBs);
--   * credentials (passwords, tokens) are only ever stored hashed.

-- Authentication ---------------------------------------------------------------

CREATE TABLE users (
    id            TEXT    PRIMARY KEY NOT NULL,
    username      TEXT    NOT NULL UNIQUE,
    password_hash TEXT    NOT NULL,                -- Argon2id PHC string
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
) STRICT;

CREATE TABLE api_tokens (
    id           TEXT    PRIMARY KEY NOT NULL,
    user_id      TEXT    REFERENCES users (id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    token_hash   BLOB    NOT NULL UNIQUE,         -- SHA-256 of the token
    scopes       TEXT    NOT NULL DEFAULT '[]',   -- JSON array
    created_at   INTEGER NOT NULL,
    expires_at   INTEGER,
    last_used_at INTEGER
) STRICT;

-- Fleet ------------------------------------------------------------------------

CREATE TABLE nodes (
    id               TEXT    PRIMARY KEY NOT NULL,
    name             TEXT    NOT NULL UNIQUE,
    status           TEXT    NOT NULL DEFAULT 'pending'
                             CHECK (status IN ('pending', 'online', 'offline', 'revoked')),
    cert_fingerprint TEXT,
    last_seen_at     INTEGER,
    created_at       INTEGER NOT NULL
) STRICT;

CREATE TABLE node_tags (
    node_id TEXT NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
    tag     TEXT NOT NULL,
    PRIMARY KEY (node_id, tag)
) STRICT, WITHOUT ROWID;

CREATE TABLE enroll_tokens (
    id         TEXT    PRIMARY KEY NOT NULL,
    token_hash BLOB    NOT NULL UNIQUE,
    node_name  TEXT    NOT NULL,
    created_by TEXT    REFERENCES users (id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at    INTEGER
) STRICT;

-- Projects, services, domains --------------------------------------------------

CREATE TABLE projects (
    id               TEXT    PRIMARY KEY NOT NULL,
    name             TEXT    NOT NULL UNIQUE,
    internal_network INTEGER NOT NULL DEFAULT 0 CHECK (internal_network IN (0, 1)),
    created_at       INTEGER NOT NULL
) STRICT;

CREATE TABLE services (
    id            TEXT    PRIMARY KEY NOT NULL,
    project_id    TEXT    NOT NULL REFERENCES projects (id) ON DELETE CASCADE,
    name          TEXT    NOT NULL,
    image         TEXT    NOT NULL,
    tier          TEXT    NOT NULL CHECK (tier IN ('critical', 'normal', 'expendable')),
    public_port   INTEGER CHECK (public_port BETWEEN 1 AND 65535),  -- NULL = internal
    env           TEXT    NOT NULL DEFAULT '{}',  -- JSON object of plain variables
    secret_keys   TEXT    NOT NULL DEFAULT '[]',  -- JSON array of referenced secret keys
    stop_grace_ms INTEGER NOT NULL CHECK (stop_grace_ms >= 0),
    desired_state TEXT    NOT NULL CHECK (desired_state IN ('running', 'stopped')),
    shed          INTEGER NOT NULL DEFAULT 0 CHECK (shed IN (0, 1)),
    placement     TEXT,                           -- node id or tag selector (M6)
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL,
    UNIQUE (project_id, name)
) STRICT;

CREATE TABLE service_domains (
    id         TEXT    PRIMARY KEY NOT NULL,
    service_id TEXT    NOT NULL REFERENCES services (id) ON DELETE CASCADE,
    hostname   TEXT    NOT NULL UNIQUE,
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX service_domains_service ON service_domains (service_id);

CREATE TABLE service_probes (
    service_id          TEXT    PRIMARY KEY NOT NULL REFERENCES services (id) ON DELETE CASCADE,
    kind                TEXT    NOT NULL CHECK (kind IN ('http', 'tcp')),
    http_path           TEXT,
    port                INTEGER CHECK (port BETWEEN 1 AND 65535),
    interval_ms         INTEGER NOT NULL CHECK (interval_ms > 0),
    timeout_ms          INTEGER NOT NULL CHECK (timeout_ms > 0),
    healthy_threshold   INTEGER NOT NULL CHECK (healthy_threshold > 0),
    unhealthy_threshold INTEGER NOT NULL CHECK (unhealthy_threshold > 0),
    CHECK ((kind = 'http') = (http_path IS NOT NULL))
) STRICT;

-- Secrets ------------------------------------------------------------------------

CREATE TABLE secrets (
    id         TEXT    PRIMARY KEY NOT NULL,
    project_id TEXT    REFERENCES projects (id) ON DELETE CASCADE,
    service_id TEXT    REFERENCES services (id) ON DELETE CASCADE,
    key        TEXT    NOT NULL,
    nonce      BLOB    NOT NULL,
    ciphertext BLOB    NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    CHECK ((project_id IS NULL) <> (service_id IS NULL))  -- exactly one scope
) STRICT;

CREATE UNIQUE INDEX secrets_project_key ON secrets (project_id, key) WHERE project_id IS NOT NULL;
CREATE UNIQUE INDEX secrets_service_key ON secrets (service_id, key) WHERE service_id IS NOT NULL;

-- Releases and deployments -------------------------------------------------------

CREATE TABLE releases (
    id         TEXT    PRIMARY KEY NOT NULL,
    service_id TEXT    NOT NULL REFERENCES services (id) ON DELETE CASCADE,
    image      TEXT    NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;

CREATE INDEX releases_service_created ON releases (service_id, created_at DESC);

CREATE TABLE deployments (
    id          TEXT    PRIMARY KEY NOT NULL,
    service_id  TEXT    NOT NULL REFERENCES services (id) ON DELETE CASCADE,
    release_id  TEXT    NOT NULL REFERENCES releases (id) ON DELETE CASCADE,
    node_id     TEXT    REFERENCES nodes (id) ON DELETE SET NULL,
    status      TEXT    NOT NULL CHECK (status IN (
                    'queued', 'pulling', 'migrating', 'starting_candidate', 'probing',
                    'cutting_over', 'draining', 'succeeded', 'rolling_back', 'failed')),
    triggered_by TEXT   NOT NULL DEFAULT 'manual',  -- manual | webhook | rollback
    started_at  INTEGER NOT NULL,
    finished_at INTEGER,
    error       TEXT
) STRICT;

CREATE INDEX deployments_service_started ON deployments (service_id, started_at DESC);
-- The deploy lock: at most one non-terminal deployment per service.
CREATE UNIQUE INDEX deployments_one_active_per_service
    ON deployments (service_id) WHERE status NOT IN ('succeeded', 'failed');

CREATE TABLE deployment_events (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    deployment_id TEXT    NOT NULL REFERENCES deployments (id) ON DELETE CASCADE,
    status        TEXT    NOT NULL,
    message       TEXT    NOT NULL DEFAULT '',
    at            INTEGER NOT NULL
) STRICT;

CREATE INDEX deployment_events_deployment ON deployment_events (deployment_id, id);

-- Shedding, monitoring and alerts ------------------------------------------------

CREATE TABLE shed_rules (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    node_id    TEXT    REFERENCES nodes (id) ON DELETE CASCADE,  -- NULL = fleet default
    config     TEXT    NOT NULL,                                 -- JSON thresholds
    updated_at INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX shed_rules_node ON shed_rules (ifnull(node_id, ''));

CREATE TABLE alert_channels (
    id                TEXT    PRIMARY KEY NOT NULL,
    name              TEXT    NOT NULL UNIQUE,
    kind              TEXT    NOT NULL CHECK (kind IN ('telegram', 'discord', 'slack', 'heartbeat')),
    config_nonce      BLOB    NOT NULL,  -- channel config holds tokens: encrypted
    config_ciphertext BLOB    NOT NULL,
    enabled           INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    created_at        INTEGER NOT NULL
) STRICT;

CREATE TABLE alerts (
    id               TEXT    PRIMARY KEY NOT NULL,
    key              TEXT    NOT NULL,
    severity         TEXT    NOT NULL CHECK (severity IN ('info', 'warning', 'critical')),
    title            TEXT    NOT NULL,
    body             TEXT    NOT NULL DEFAULT '',
    node_id          TEXT    REFERENCES nodes (id) ON DELETE SET NULL,
    service_id       TEXT    REFERENCES services (id) ON DELETE SET NULL,
    created_at       INTEGER NOT NULL,
    resolved_at      INTEGER,
    last_notified_at INTEGER
) STRICT;

CREATE INDEX alerts_key_created ON alerts (key, created_at DESC);

CREATE TABLE metric_rollups (
    node_id      TEXT    NOT NULL REFERENCES nodes (id) ON DELETE CASCADE,
    subject      TEXT    NOT NULL,  -- 'host' or 'service:<id>'
    metric       TEXT    NOT NULL,  -- 'cpu_percent', 'memory_bytes', ...
    bucket_start INTEGER NOT NULL,  -- start of the 1-minute bucket
    min          REAL    NOT NULL,
    max          REAL    NOT NULL,
    avg          REAL    NOT NULL,
    samples      INTEGER NOT NULL CHECK (samples > 0),
    PRIMARY KEY (node_id, subject, metric, bucket_start)
) STRICT, WITHOUT ROWID;

CREATE INDEX metric_rollups_bucket ON metric_rollups (bucket_start);

-- Security bookkeeping -----------------------------------------------------------

CREATE TABLE audit_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    actor_kind TEXT    NOT NULL CHECK (actor_kind IN ('user', 'token', 'webhook', 'system')),
    actor_id   TEXT,
    action     TEXT    NOT NULL,
    target     TEXT    NOT NULL DEFAULT '',
    details    TEXT    NOT NULL DEFAULT '{}',  -- JSON, never secret values
    at         INTEGER NOT NULL
) STRICT;

CREATE INDEX audit_log_at ON audit_log (at);

CREATE TABLE webhook_nonces (
    nonce       TEXT    PRIMARY KEY NOT NULL,
    service_id  TEXT    REFERENCES services (id) ON DELETE CASCADE,
    received_at INTEGER NOT NULL
) STRICT;

CREATE INDEX webhook_nonces_received ON webhook_nonces (received_at);
