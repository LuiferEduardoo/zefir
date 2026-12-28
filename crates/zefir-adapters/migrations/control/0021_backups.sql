-- Database backups (plan 0011).

-- S3-compatible destinations. The secret access key is sealed (key id, nonce,
-- ciphertext) with associated data binding it to this id, endpoint, bucket and
-- access key.
CREATE TABLE backup_destinations (
    id            TEXT    PRIMARY KEY NOT NULL,
    name          TEXT    NOT NULL UNIQUE,
    endpoint      TEXT    NOT NULL,
    region        TEXT    NOT NULL,
    bucket        TEXT    NOT NULL,
    prefix        TEXT,
    access_key_id TEXT    NOT NULL,
    addressing    TEXT    NOT NULL CHECK (addressing IN ('path', 'virtual_host')),
    key_id        TEXT    NOT NULL,
    nonce         BLOB    NOT NULL,
    ciphertext    BLOB    NOT NULL,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
) STRICT;

-- What to back up, where to and when. A NULL destination is the node's disk; a
-- destination in use cannot be deleted.
CREATE TABLE backup_policies (
    id             TEXT    PRIMARY KEY NOT NULL,
    service_id     TEXT    NOT NULL REFERENCES services (id) ON DELETE CASCADE,
    engine         TEXT    NOT NULL
                           CHECK (engine IN ('postgres', 'mysql', 'mariadb', 'mongodb')),
    database       TEXT,
    username       TEXT    NOT NULL,
    password_key   TEXT    NOT NULL,
    destination_id TEXT    REFERENCES backup_destinations (id),
    schedule       TEXT    NOT NULL,
    keep           INTEGER NOT NULL CHECK (keep BETWEEN 1 AND 365),
    next_run_at    INTEGER,
    created_at     INTEGER NOT NULL,
    updated_at     INTEGER NOT NULL
) STRICT;

CREATE INDEX backup_policies_service ON backup_policies (service_id, created_at);
CREATE INDEX backup_policies_destination ON backup_policies (destination_id);
CREATE INDEX backup_policies_due ON backup_policies (next_run_at)
    WHERE next_run_at IS NOT NULL;

-- History of backups and restores. It references nothing: backups outlive their
-- policy, service, project and node, so the row holds the names and all that a
-- restore needs. `destination` is 'local' or the id of a destination.
CREATE TABLE backups (
    id                  TEXT    PRIMARY KEY NOT NULL,
    kind                TEXT    NOT NULL
                                CHECK (kind IN ('scheduled', 'manual', 'pre_restore', 'restore')),
    policy_id           TEXT,
    service_id          TEXT    NOT NULL,
    project_name        TEXT    NOT NULL,
    service_name        TEXT    NOT NULL,
    node_id             TEXT    NOT NULL,
    engine              TEXT    NOT NULL
                                CHECK (engine IN ('postgres', 'mysql', 'mariadb', 'mongodb')),
    database            TEXT,
    username            TEXT    NOT NULL,
    password_key        TEXT    NOT NULL,
    destination         TEXT    NOT NULL,
    object_key          TEXT    NOT NULL,
    status              TEXT    NOT NULL
                                CHECK (status IN ('queued', 'running', 'succeeded', 'failed')),
    phase               TEXT,
    size                INTEGER,
    sha256              TEXT,
    error               TEXT,
    source_id           TEXT,
    requested_by        TEXT,
    created_at          INTEGER NOT NULL,
    dispatched_at       INTEGER,
    reported_at         INTEGER NOT NULL,
    started_at          INTEGER,
    finished_at         INTEGER,
    delete_requested_at INTEGER,
    delete_error        TEXT
) STRICT;

CREATE INDEX backups_created ON backups (created_at DESC, id DESC);
CREATE INDEX backups_service ON backups (project_name, service_name, created_at DESC);
CREATE INDEX backups_policy ON backups (policy_id, created_at DESC);
CREATE INDEX backups_destination ON backups (destination);
CREATE INDEX backups_active ON backups (service_id, node_id)
    WHERE status IN ('queued', 'running');
CREATE INDEX backups_deleting ON backups (delete_requested_at)
    WHERE delete_requested_at IS NOT NULL;
