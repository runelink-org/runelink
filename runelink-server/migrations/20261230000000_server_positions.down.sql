DROP TRIGGER server_users_set_updated_at ON server_users;
CREATE TRIGGER server_users_set_updated_at
    BEFORE UPDATE ON server_users
    FOR EACH ROW
    EXECUTE FUNCTION set_updated_at();
ALTER TABLE user_remote_server_memberships DROP COLUMN position;
ALTER TABLE server_users DROP COLUMN position;
