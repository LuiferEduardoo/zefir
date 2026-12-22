-- How deployments hand over from the live container (M6e: imported
-- databases must never be mounted by two containers at once):
-- `blue-green` (start the new container first, the default) or `stop-first`
-- (stop the live container before starting the new one).
ALTER TABLE services ADD COLUMN deploy_strategy TEXT NOT NULL DEFAULT 'blue-green'
    CHECK (deploy_strategy IN ('blue-green', 'stop-first'));
