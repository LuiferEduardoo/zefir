-- What a dashboard user may do: the highest scope their sessions hold, and the
-- limit of the API tokens they own. Users created before roles existed were all
-- administrators and stay so.
ALTER TABLE users ADD COLUMN role TEXT NOT NULL DEFAULT 'admin'
    CHECK (role IN ('read', 'deploy', 'admin'));
