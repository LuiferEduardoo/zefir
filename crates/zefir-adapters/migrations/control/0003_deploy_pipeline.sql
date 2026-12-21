-- Blue-green deploy pipeline (M2).

-- Releases are recorded when a deployment is queued; `deployed_at` is set when a
-- deployment of the release cuts traffic over, and `digest` holds the registry
-- digest the image resolved to (rollbacks deploy it).
ALTER TABLE releases ADD COLUMN digest TEXT;
ALTER TABLE releases ADD COLUMN deployed_at INTEGER;

CREATE INDEX releases_service_deployed
    ON releases (service_id, deployed_at DESC) WHERE deployed_at IS NOT NULL;

-- Optional migration command (JSON array of argv), run before the candidate starts.
ALTER TABLE services ADD COLUMN migrate_cmd TEXT;

-- Recovery scans unfinished deployments on startup.
CREATE INDEX deployments_active
    ON deployments (started_at) WHERE status NOT IN ('succeeded', 'failed');
