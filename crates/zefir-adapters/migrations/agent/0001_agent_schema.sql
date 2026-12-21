-- Agent schema (agent.db): the node-local copy of desired state that lets an agent
-- keep working while the Control Plane is unreachable.
--
-- Conventions: ids are UUID text, timestamps are INTEGER Unix milliseconds (UTC).

-- Desired state received from the Control Plane.
CREATE TABLE desired_services (
    service_id   TEXT    PRIMARY KEY NOT NULL,
    project_name TEXT    NOT NULL,
    service_name TEXT    NOT NULL,
    spec         TEXT    NOT NULL,             -- JSON service spec (image, env, domains, ...)
    revision     INTEGER NOT NULL DEFAULT 0,   -- monotonically increasing per service
    updated_at   INTEGER NOT NULL,
    UNIQUE (project_name, service_name)
) STRICT;

-- Secrets for local services, re-encrypted with the node key.
CREATE TABLE secrets_cache (
    service_id TEXT    NOT NULL REFERENCES desired_services (service_id) ON DELETE CASCADE,
    key        TEXT    NOT NULL,
    nonce      BLOB    NOT NULL,
    ciphertext BLOB    NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (service_id, key)
) STRICT;

-- Priority Shedding controller state (single row).
CREATE TABLE shed_state (
    id             INTEGER PRIMARY KEY NOT NULL CHECK (id = 1),
    phase          TEXT    NOT NULL DEFAULT 'normal',
    rules          TEXT    NOT NULL DEFAULT '{}',  -- JSON thresholds from the Control Plane
    shed_services  TEXT    NOT NULL DEFAULT '[]',  -- JSON array of service ids, in shed order
    phase_since    INTEGER NOT NULL DEFAULT 0,
    last_action_at INTEGER
) STRICT;

-- Idempotency: commands already applied (by Control Plane command id).
CREATE TABLE applied_commands (
    command_id TEXT    PRIMARY KEY NOT NULL,
    kind       TEXT    NOT NULL,
    applied_at INTEGER NOT NULL,
    outcome    TEXT    NOT NULL DEFAULT 'ok'
) STRICT;

CREATE INDEX applied_commands_applied_at ON applied_commands (applied_at);

-- Events buffered while the Control Plane is unreachable (bounded by the agent).
CREATE TABLE outbox_events (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    kind       TEXT    NOT NULL,
    payload    TEXT    NOT NULL,  -- JSON
    created_at INTEGER NOT NULL,
    attempts   INTEGER NOT NULL DEFAULT 0
) STRICT;

-- 1-minute metric rollups kept locally (default retention: 7 days).
CREATE TABLE metric_rollups (
    subject      TEXT    NOT NULL,  -- 'host' or 'service:<id>'
    metric       TEXT    NOT NULL,
    bucket_start INTEGER NOT NULL,
    min          REAL    NOT NULL,
    max          REAL    NOT NULL,
    avg          REAL    NOT NULL,
    samples      INTEGER NOT NULL CHECK (samples > 0),
    PRIMARY KEY (subject, metric, bucket_start)
) STRICT, WITHOUT ROWID;
