-- GitHub sources and builds on the server (plan 0009).

-- GitHub Apps created through the manifest flow. The private key, webhook
-- secret and client secret are sealed (key id, nonce, ciphertext); their
-- associated data binds each one to its app and purpose.
CREATE TABLE github_apps (
    id                   TEXT    PRIMARY KEY,
    app_id               INTEGER NOT NULL UNIQUE,
    slug                 TEXT    NOT NULL,
    name                 TEXT    NOT NULL,
    owner                TEXT    NOT NULL,
    html_url             TEXT    NOT NULL,
    client_id            TEXT    NOT NULL,
    key_key_id           TEXT    NOT NULL,
    key_nonce            BLOB    NOT NULL,
    key_ciphertext       BLOB    NOT NULL,
    webhook_key_id       TEXT    NOT NULL,
    webhook_nonce        BLOB    NOT NULL,
    webhook_ciphertext   BLOB    NOT NULL,
    client_key_id        TEXT    NOT NULL,
    client_nonce         BLOB    NOT NULL,
    client_ciphertext    BLOB    NOT NULL,
    created_at           INTEGER NOT NULL
);

-- Installations of those apps (GitHub's installation id is the key).
CREATE TABLE github_installations (
    id                   INTEGER PRIMARY KEY,
    app_id               TEXT    NOT NULL REFERENCES github_apps (id) ON DELETE CASCADE,
    account              TEXT    NOT NULL,
    account_type         TEXT    NOT NULL,
    repository_selection TEXT    NOT NULL,
    suspended            INTEGER NOT NULL DEFAULT 0,
    created_at           INTEGER NOT NULL,
    updated_at           INTEGER NOT NULL
);
CREATE INDEX github_installations_app ON github_installations (app_id);

-- Pending browser round trips to GitHub: SHA-256 of the state value, bound to
-- the dashboard session that started it, single use.
CREATE TABLE github_states (
    hash         BLOB    PRIMARY KEY,
    purpose      TEXT    NOT NULL CHECK (purpose IN ('manifest', 'install')),
    session_id   TEXT    NOT NULL,
    user_id      TEXT    NOT NULL,
    app_id       TEXT,
    organization TEXT,
    expires_at   INTEGER NOT NULL
);

-- Delivery ids of accepted webhooks (replay protection).
CREATE TABLE github_deliveries (
    id          TEXT    PRIMARY KEY,
    received_at INTEGER NOT NULL
);
CREATE INDEX github_deliveries_received ON github_deliveries (received_at);

-- The GitHub source of a service built on the server (none: the service
-- deploys images). build_args is a JSON object, build_secrets a JSON array of
-- secret keys.
CREATE TABLE service_git_sources (
    service_id      TEXT    PRIMARY KEY REFERENCES services (id) ON DELETE CASCADE,
    app_id          TEXT    NOT NULL REFERENCES github_apps (id),
    installation_id INTEGER NOT NULL,
    repository      TEXT    NOT NULL,
    repository_id   INTEGER NOT NULL,
    branch          TEXT    NOT NULL,
    dockerfile      TEXT    NOT NULL,
    context         TEXT    NOT NULL,
    build_args      TEXT    NOT NULL DEFAULT '{}',
    build_secrets   TEXT    NOT NULL DEFAULT '[]',
    auto_deploy     INTEGER NOT NULL DEFAULT 1
);
CREATE INDEX service_git_sources_repository ON service_git_sources (repository_id);

-- Builds of those services, and the stored tail of their logs.
CREATE TABLE builds (
    id             TEXT    PRIMARY KEY,
    service_id     TEXT    NOT NULL REFERENCES services (id) ON DELETE CASCADE,
    node_id        TEXT,
    status         TEXT    NOT NULL,
    trigger        TEXT    NOT NULL,
    commit_sha     TEXT    NOT NULL,
    commit_message TEXT,
    commit_author  TEXT,
    branch         TEXT    NOT NULL,
    deploy         INTEGER NOT NULL,
    image          TEXT,
    image_id       TEXT,
    release_id     TEXT,
    rollout_id     TEXT,
    error          TEXT,
    created_at     INTEGER NOT NULL,
    started_at     INTEGER,
    finished_at    INTEGER
);
CREATE INDEX builds_service ON builds (service_id, created_at DESC);
CREATE INDEX builds_unfinished ON builds (status)
    WHERE status IN ('queued', 'fetching', 'building');

CREATE TABLE build_logs (
    build_id TEXT PRIMARY KEY REFERENCES builds (id) ON DELETE CASCADE,
    log      TEXT NOT NULL
);
