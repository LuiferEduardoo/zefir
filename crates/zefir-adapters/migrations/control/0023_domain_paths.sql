-- Domains with a path (plan 0012): a hostname may belong to several services, each
-- with its own path. An empty path is the whole host; it is not NULL because
-- SQLite treats every NULL as different, so the UNIQUE would not hold.
-- SQLite cannot drop a UNIQUE constraint, so the table is rebuilt; nothing
-- references `service_domains`.
CREATE TABLE service_domains_new (
    id         TEXT    PRIMARY KEY NOT NULL,
    service_id TEXT    NOT NULL REFERENCES services (id) ON DELETE CASCADE,
    hostname   TEXT    NOT NULL,
    path       TEXT    NOT NULL DEFAULT '' CHECK (path = '' OR path LIKE '/_%'),
    created_at INTEGER NOT NULL,
    UNIQUE (hostname, path)
) STRICT;

INSERT INTO service_domains_new (id, service_id, hostname, created_at)
    SELECT id, service_id, hostname, created_at FROM service_domains;

DROP TABLE service_domains;
ALTER TABLE service_domains_new RENAME TO service_domains;

CREATE INDEX service_domains_service ON service_domains (service_id);
