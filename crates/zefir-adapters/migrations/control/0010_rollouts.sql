-- Rollouts (M6 fan-out): one deploy or rollback of a release to every node a
-- service is placed on creates one deployment per node, all sharing a
-- `rollout_id`. Deployments recorded before rollouts existed each form a
-- rollout of their own, identified like the deployment.
ALTER TABLE deployments ADD COLUMN rollout_id TEXT;
UPDATE deployments SET rollout_id = id;

-- The deployments of a rollout.
CREATE INDEX deployments_rollout ON deployments (rollout_id) WHERE rollout_id IS NOT NULL;
