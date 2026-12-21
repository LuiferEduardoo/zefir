-- Per-service webhook signing secrets. HMAC verification needs the plaintext, so
-- the secret is sealed with the master key (like `secrets`), never hashed.
CREATE TABLE service_webhooks (
    service_id TEXT    PRIMARY KEY NOT NULL REFERENCES services (id) ON DELETE CASCADE,
    key_id     TEXT    NOT NULL,
    nonce      BLOB    NOT NULL,
    ciphertext BLOB    NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
) STRICT;
