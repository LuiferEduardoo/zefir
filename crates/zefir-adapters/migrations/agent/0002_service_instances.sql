-- The live container of each service on this node (blue-green deploys give every
-- container a distinct name). Written at cutover, read by crash recovery and by
-- start/stop/restart.
CREATE TABLE service_instances (
    service_id TEXT    PRIMARY KEY NOT NULL,
    container  TEXT    NOT NULL UNIQUE,
    release_id TEXT    NOT NULL,
    image      TEXT    NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;
