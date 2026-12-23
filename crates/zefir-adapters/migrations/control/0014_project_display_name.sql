-- Optional human-friendly label of a project. The `name` slug stays immutable
-- (it is part of container, network and webhook names); NULL shows the name.
ALTER TABLE projects ADD COLUMN display_name TEXT;
