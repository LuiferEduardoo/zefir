-- Self-update (docs/updates.md): the operator's settings and what the Control
-- Plane remembers between release checks. One row each (id = 1).
CREATE TABLE update_settings (
    id           INTEGER PRIMARY KEY CHECK (id = 1),
    mode         TEXT    NOT NULL,
    window_start INTEGER NOT NULL,
    window_end   INTEGER NOT NULL
);

CREATE TABLE update_state (
    id                  INTEGER PRIMARY KEY CHECK (id = 1),
    checked_at          INTEGER,
    check_error         TEXT,
    latest_version      TEXT,
    latest_name         TEXT,
    latest_notes        TEXT,
    latest_url          TEXT,
    latest_published_at TEXT,
    latest_installable  INTEGER,
    request_version     TEXT,
    requested_at        INTEGER,
    seen_run            TEXT,
    skipped_version     TEXT
);
