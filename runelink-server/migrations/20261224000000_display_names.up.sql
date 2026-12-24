ALTER TABLE users ADD COLUMN display_name TEXT;

-- A remote user's record keeps the updated_at their home host gave it, so
-- that an older copy never replaces a newer one. The trigger set the time it
-- was stored here instead.
DROP TRIGGER users_set_updated_at ON users;
