-- Where a home user keeps each server they are in, from 0. Servers they joined
-- since they last moved one have none and come last.
ALTER TABLE server_users ADD COLUMN position INTEGER;
ALTER TABLE user_remote_server_memberships ADD COLUMN position INTEGER;

-- Moving a server doesn't change the membership that others see.
DROP TRIGGER server_users_set_updated_at ON server_users;
CREATE TRIGGER server_users_set_updated_at
    BEFORE UPDATE OF role ON server_users
    FOR EACH ROW
    EXECUTE FUNCTION set_updated_at();
