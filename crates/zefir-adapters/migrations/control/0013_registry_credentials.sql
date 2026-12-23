-- Private container registry credentials (plan 0005): one per registry host,
-- used by every project. Only the sealed password is stored (key id, nonce,
-- ciphertext); its associated data binds it to the host and username.
CREATE TABLE registry_credentials (
    id         TEXT    PRIMARY KEY,
    host       TEXT    NOT NULL UNIQUE,
    username   TEXT    NOT NULL,
    key_id     TEXT    NOT NULL,
    nonce      BLOB    NOT NULL,
    ciphertext BLOB    NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
