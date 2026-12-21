-- Retention cleanup deletes rollups by bucket time across subjects (M3).
CREATE INDEX metric_rollups_bucket ON metric_rollups (bucket_start);
