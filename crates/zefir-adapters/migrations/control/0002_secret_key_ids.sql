-- Record which master key sealed each value, so keys can be rotated
-- (see `zefir_adapters::crypto`).
ALTER TABLE secrets ADD COLUMN key_id TEXT NOT NULL DEFAULT '';
