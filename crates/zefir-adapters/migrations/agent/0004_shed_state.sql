-- Priority Shedding (M4): the rest of the controller state, so a restarted agent
-- resumes where it stopped instead of restarting everything. `rules` holds the
-- policy override set through the API ('{}' = none: the configuration applies).
ALTER TABLE shed_state ADD COLUMN last_transition_at INTEGER;
ALTER TABLE shed_state ADD COLUMN last_action TEXT;  -- JSON {kind, at, services}
ALTER TABLE shed_state ADD COLUMN restored TEXT NOT NULL DEFAULT '[]';  -- JSON service refs
ALTER TABLE shed_state ADD COLUMN pinned TEXT NOT NULL DEFAULT '[]';    -- JSON service ids
ALTER TABLE shed_state ADD COLUMN paused INTEGER NOT NULL DEFAULT 0 CHECK (paused IN (0, 1));
