-- Alerts of failed backups and restores (plan 0011). SQLite cannot alter a CHECK
-- constraint, so the table is rebuilt; nothing references `alerts`.
CREATE TABLE alerts_new (
    id           TEXT    PRIMARY KEY NOT NULL,
    kind         TEXT    NOT NULL CHECK (kind IN (
                     'service_down', 'crash_loop', 'heartbeat_lost', 'disk_usage',
                     'deploy_failed', 'deploy_rolled_back', 'service_restarted',
                     'shedding', 'backup_failed', 'test')),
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

INSERT INTO alerts_new (id, kind, severity, fingerprint, node, service_id, project_name,
                        service_name, title, message, created_at, resolved_at, notified_at,
                        suppressed)
    SELECT id, kind, severity, fingerprint, node, service_id, project_name, service_name,
           title, message, created_at, resolved_at, notified_at, suppressed
    FROM alerts;

DROP TABLE alerts;
ALTER TABLE alerts_new RENAME TO alerts;

CREATE INDEX alerts_created ON alerts (created_at DESC);
CREATE INDEX alerts_open_fingerprint ON alerts (fingerprint, created_at DESC)
    WHERE resolved_at IS NULL;
