-- The mirrored `deployments` table gains the `rollout_id` column of `cp.db`, so
-- both databases keep sharing one deployment repository. Rollouts are a Control
-- Plane notion: the column stays NULL here.
ALTER TABLE deployments ADD COLUMN rollout_id TEXT;
