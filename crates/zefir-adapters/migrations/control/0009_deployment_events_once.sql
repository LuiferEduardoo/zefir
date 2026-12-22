-- A deployment event is identified by its deployment, status, message and time:
-- the progress sink records each event a remote node reports exactly once, even
-- when two sessions of the same node (an old one still closing and the new
-- one) upsert the same snapshot at once. Duplicates recorded before this
-- migration are dropped first, keeping the earliest copy.
DELETE FROM deployment_events
WHERE id NOT IN (
    SELECT min(id) FROM deployment_events GROUP BY deployment_id, status, message, at
);

CREATE UNIQUE INDEX deployment_events_once
    ON deployment_events (deployment_id, status, message, at);
