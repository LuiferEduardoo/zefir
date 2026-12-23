-- The tail of a container's output attached to a deployment event (plan 0008).
ALTER TABLE deployment_events ADD COLUMN output TEXT;
