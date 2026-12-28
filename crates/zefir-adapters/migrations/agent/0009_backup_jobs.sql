-- Backup and restore jobs of this node (plan 0011). They let a restarted agent
-- fail what was interrupted and remove what it left behind: partial uploads
-- and temporary databases. No credential is ever stored here.
CREATE TABLE backup_jobs (
    id            TEXT    PRIMARY KEY NOT NULL,
    service_id    TEXT    NOT NULL,
    kind          TEXT    NOT NULL CHECK (kind IN ('backup', 'restore')),
    status        TEXT    NOT NULL CHECK (status IN ('queued', 'running', 'succeeded', 'failed')),
    phase         TEXT,
    engine        TEXT    NOT NULL,
    database      TEXT,              -- NULL: every database (MongoDB)
    username      TEXT    NOT NULL,
    password_key  TEXT    NOT NULL,  -- the name of the secret, not its value
    destination   TEXT    NOT NULL,  -- 'local' or the destination's id
    object        TEXT,              -- JSON: the stored dump
    safety        TEXT,              -- JSON: the safety backup of a restore
    upload_key    TEXT,              -- the object being uploaded...
    upload_id     TEXT,              -- ...and its multipart upload id
    needs_cleanup INTEGER NOT NULL DEFAULT 0 CHECK (needs_cleanup IN (0, 1)),
    error         TEXT,
    created_at    INTEGER NOT NULL,
    started_at    INTEGER,
    finished_at   INTEGER
) STRICT;

CREATE INDEX backup_jobs_unfinished
    ON backup_jobs (created_at) WHERE status IN ('queued', 'running');
CREATE INDEX backup_jobs_uploads
    ON backup_jobs (destination) WHERE upload_id IS NOT NULL;
