-- Remote agents (M6): the agent keeps its own desired state, deployment history,
-- outbox and identity, because it cannot write the Control Plane's `cp.db`.

-- Secrets of desired services, sealed with the node key. Rebuilt rather than
-- altered: the primary key gains the scope (a project secret and a service secret
-- may share a key) and every row needs the id of the key that sealed it. Nothing
-- wrote the old table, so no row is lost.
DROP TABLE secrets_cache;

CREATE TABLE secrets_cache (
    service_id TEXT    NOT NULL REFERENCES desired_services (service_id) ON DELETE CASCADE,
    scope      TEXT    NOT NULL CHECK (scope IN ('project', 'service')),  -- the service's project or itself
    key        TEXT    NOT NULL,
    id         TEXT    NOT NULL,  -- secret id (UUID)
    key_id     TEXT    NOT NULL,  -- the node key that sealed the value
    nonce      BLOB    NOT NULL,
    ciphertext BLOB    NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (service_id, scope, key)
) STRICT;

-- Applied commands store the agent's encoded reply (opaque bytes), so `outcome`
-- becomes a BLOB. SQLite cannot change a column type: rebuild the table.
CREATE TABLE applied_commands_new (
    command_id TEXT    PRIMARY KEY NOT NULL,
    kind       TEXT    NOT NULL,
    applied_at INTEGER NOT NULL,
    outcome    BLOB    NOT NULL
) STRICT;

INSERT INTO applied_commands_new (command_id, kind, applied_at, outcome)
    SELECT command_id, kind, applied_at, CAST(outcome AS BLOB) FROM applied_commands;

DROP TABLE applied_commands;
ALTER TABLE applied_commands_new RENAME TO applied_commands;

CREATE INDEX applied_commands_applied_at ON applied_commands (applied_at);

-- Bounded outbox eviction looks up the oldest entries of each kind.
CREATE INDEX outbox_events_kind ON outbox_events (kind, seq);

-- Deployments run on this node. Same columns as in `cp.db`, so the Control
-- Plane's deployment and release repositories work unchanged against `agent.db`.
-- No foreign keys: releases arrive with their deployment and the services they
-- reference are not necessarily in `desired_services`.
CREATE TABLE releases (
    id          TEXT    PRIMARY KEY NOT NULL,
    service_id  TEXT    NOT NULL,
    image       TEXT    NOT NULL,
    digest      TEXT,
    created_at  INTEGER NOT NULL,
    deployed_at INTEGER
) STRICT;

CREATE INDEX releases_service_deployed
    ON releases (service_id, deployed_at DESC) WHERE deployed_at IS NOT NULL;

CREATE TABLE deployments (
    id           TEXT    PRIMARY KEY NOT NULL,
    service_id   TEXT    NOT NULL,
    release_id   TEXT    NOT NULL,
    status       TEXT    NOT NULL CHECK (status IN (
                     'queued', 'pulling', 'migrating', 'starting_candidate', 'probing',
                     'cutting_over', 'draining', 'succeeded', 'rolling_back', 'failed')),
    triggered_by TEXT    NOT NULL DEFAULT 'manual',
    started_at   INTEGER NOT NULL,
    finished_at  INTEGER,
    error        TEXT
) STRICT;

CREATE INDEX deployments_service_started ON deployments (service_id, started_at DESC);
-- The node-local deploy lock: at most one non-terminal deployment per service.
CREATE UNIQUE INDEX deployments_one_active_per_service
    ON deployments (service_id) WHERE status NOT IN ('succeeded', 'failed');
CREATE INDEX deployments_active
    ON deployments (started_at) WHERE status NOT IN ('succeeded', 'failed');

CREATE TABLE deployment_events (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    deployment_id TEXT    NOT NULL,
    status        TEXT    NOT NULL,
    message       TEXT    NOT NULL DEFAULT '',
    at            INTEGER NOT NULL
) STRICT;

CREATE INDEX deployment_events_deployment ON deployment_events (deployment_id, id);

-- Who this node is and which Control Plane it trusts (single row, written at
-- enrollment). The CA fingerprint is pinned: SHA-256 of the CA certificate, hex.
CREATE TABLE identity (
    id                INTEGER PRIMARY KEY NOT NULL CHECK (id = 1),
    node_id           TEXT    NOT NULL,
    control_plane_url TEXT    NOT NULL,
    ca_fingerprint    TEXT    NOT NULL
) STRICT;
