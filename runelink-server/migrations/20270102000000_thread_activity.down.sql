DROP TRIGGER server_threads_set_updated_at ON server_threads;
CREATE TRIGGER server_threads_set_updated_at
    BEFORE UPDATE ON server_threads
    FOR EACH ROW
    EXECUTE FUNCTION set_updated_at();

ALTER TABLE server_threads DROP COLUMN latest_message_at;
