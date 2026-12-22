-- Service volumes (M6e prerequisite: migrated workloads keep their data).
-- A JSON array of `{"source", "target", "read_only"}` objects, in mount order:
-- `source` is a Docker volume name or, when it starts with `/`, a host path
-- (bind mount). Every existing service has none.
ALTER TABLE services ADD COLUMN volumes TEXT NOT NULL DEFAULT '[]';
