-- How clients connect to a service (catalog databases): a JSON object with
-- the URL parts and the names of the secrets holding the password and the full
-- URL; never a password. NULL for services without one.
ALTER TABLE services ADD COLUMN connection TEXT;
