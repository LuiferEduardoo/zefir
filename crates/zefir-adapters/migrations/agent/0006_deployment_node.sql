-- The mirrored `deployments` table gains the `node_id` column of `cp.db`, so both
-- databases share one deployment repository. A node does not record which node
-- it is on its own copies: the column stays NULL here.
ALTER TABLE deployments ADD COLUMN node_id TEXT;
