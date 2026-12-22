-- The fleet (M6): the Control Plane's node registry and per-node deployments.

-- Nodes. `local` marks the node the Control Plane runs on (all-in-one mode): its
-- agent is embedded in the Control Plane, so it never connects over gRPC and
-- has no certificate. `agent_version` is what the agent sent in its last
-- `Hello`. A renewed certificate keeps the previous one valid until it expires
-- (`prev_cert_*`); `cert_fingerprint` (migration 0001) and the `prev_` one are
-- lowercase hex SHA-256 of the DER certificate.
ALTER TABLE nodes ADD COLUMN local INTEGER NOT NULL DEFAULT 0 CHECK (local IN (0, 1));
ALTER TABLE nodes ADD COLUMN agent_version TEXT;
ALTER TABLE nodes ADD COLUMN cert_not_after INTEGER;
ALTER TABLE nodes ADD COLUMN prev_cert_fingerprint TEXT;
ALTER TABLE nodes ADD COLUMN prev_cert_not_after INTEGER;

-- At most one local node.
CREATE UNIQUE INDEX nodes_one_local ON nodes (local) WHERE local = 1;
-- A connection is authenticated by looking its certificate up.
CREATE UNIQUE INDEX nodes_cert_fingerprint ON nodes (cert_fingerprint)
    WHERE cert_fingerprint IS NOT NULL;
CREATE UNIQUE INDEX nodes_prev_cert_fingerprint ON nodes (prev_cert_fingerprint)
    WHERE prev_cert_fingerprint IS NOT NULL;

-- The deploy lock becomes per (service, node): a rollout runs one deployment on
-- each target node at once. Deployments recorded before the fleet existed have
-- no node until the local node adopts them at startup; `ifnull` keeps them
-- under one lock per service meanwhile (NULLs are distinct in unique indexes).
DROP INDEX deployments_one_active_per_service;
CREATE UNIQUE INDEX deployments_one_active_per_service_node
    ON deployments (service_id, ifnull(node_id, ''))
    WHERE status NOT IN ('succeeded', 'failed');
-- The deployments of a node.
CREATE INDEX deployments_node_started ON deployments (node_id, started_at DESC);
