-- Enrollment and the internal CA (M6b).

-- Enrollment tokens. Migration 0001 created this table but nothing ever wrote
-- it, so it is recreated: `node_name` becomes optional (the agent may choose
-- it), `tags` (JSON array) are the tags the enrolled node gets, and `node_id`
-- records which node redeemed the token. Only the SHA-256 of a token is
-- stored, never the token. `used_at` is set in the same transaction that
-- inserts the node.
DROP TABLE enroll_tokens;
CREATE TABLE enroll_tokens (
    id         TEXT    PRIMARY KEY NOT NULL,
    token_hash BLOB    NOT NULL UNIQUE CHECK (length(token_hash) = 32),
    node_name  TEXT,
    tags       TEXT    NOT NULL DEFAULT '[]',
    created_by TEXT    REFERENCES users (id) ON DELETE SET NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    used_at    INTEGER,
    node_id    TEXT    REFERENCES nodes (id) ON DELETE SET NULL
) STRICT;
CREATE INDEX enroll_tokens_expires ON enroll_tokens (expires_at) WHERE used_at IS NULL;

-- The fleet's internal CA (single row). The private key (PKCS#8 PEM) is sealed
-- with the master key (`key_id`, `nonce`, `ciphertext`, like `secrets`), so a
-- backup of `cp.db` plus the master key restores the CA.
CREATE TABLE pki (
    id             INTEGER PRIMARY KEY NOT NULL CHECK (id = 1),
    ca_cert_pem    TEXT    NOT NULL,
    key_id         TEXT    NOT NULL,
    key_nonce      BLOB    NOT NULL,
    key_ciphertext BLOB    NOT NULL,
    created_at     INTEGER NOT NULL
) STRICT;
