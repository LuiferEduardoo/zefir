-- Alerting (M3). The M0 placeholders `alerts` and `alert_channels` were never
-- written to, so they are replaced rather than altered.

DROP TABLE alerts;
DROP TABLE alert_channels;

-- Notification destinations. The configuration (bot tokens, webhook URLs) is a
-- credential: it is sealed with the master key like `secrets`, never stored in
-- plain text. `summary` is a non-secret description for listings.
CREATE TABLE alert_channels (
    id                TEXT    PRIMARY KEY NOT NULL,
    name              TEXT    NOT NULL UNIQUE,
    kind              TEXT    NOT NULL CHECK (kind IN ('telegram', 'discord', 'slack')),
    enabled           INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1)),
    min_severity      TEXT    NOT NULL CHECK (min_severity IN ('info', 'warning', 'critical')),
    summary           TEXT    NOT NULL DEFAULT '',
    key_id            TEXT    NOT NULL,
    config_nonce      BLOB    NOT NULL,
    config_ciphertext BLOB    NOT NULL,
    created_at        INTEGER NOT NULL,
    updated_at        INTEGER NOT NULL
) STRICT;

-- Alert history: one row per firing condition (or one-off event), updated when
-- the condition resolves. Service and node are denormalized so history survives
-- deletions.
CREATE TABLE alerts (
    id           TEXT    PRIMARY KEY NOT NULL,
    kind         TEXT    NOT NULL CHECK (kind IN (
                     'service_down', 'crash_loop', 'heartbeat_lost', 'disk_usage',
                     'deploy_failed', 'deploy_rolled_back', 'service_restarted',
                     'shedding', 'test')),
    severity     TEXT    NOT NULL CHECK (severity IN ('info', 'warning', 'critical')),
    fingerprint  TEXT    NOT NULL,
    node         TEXT,
    service_id   TEXT,
    project_name TEXT,
    service_name TEXT,
    title        TEXT    NOT NULL,
    message      TEXT    NOT NULL DEFAULT '',
    created_at   INTEGER NOT NULL,
    resolved_at  INTEGER,
    notified_at  INTEGER,
    suppressed   TEXT,
    CHECK ((service_id IS NULL) = (project_name IS NULL)
       AND (service_id IS NULL) = (service_name IS NULL))
) STRICT;

CREATE INDEX alerts_created ON alerts (created_at DESC);
CREATE INDEX alerts_open_fingerprint ON alerts (fingerprint, created_at DESC)
    WHERE resolved_at IS NULL;
