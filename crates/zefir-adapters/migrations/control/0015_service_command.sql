-- Optional argv replacing the image's CMD in service containers (JSON array of
-- strings); NULL runs the image's default command.
ALTER TABLE services ADD COLUMN command TEXT;
