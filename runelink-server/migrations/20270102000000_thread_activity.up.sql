-- When the latest message in a thread was sent, even if it is deleted since,
-- so that sorting threads by activity doesn't read their messages. A thread
-- without messages has none, and was last active when it was created.
ALTER TABLE server_threads ADD COLUMN latest_message_at TIMESTAMPTZ;

-- Activity doesn't change the thread that others see.
DROP TRIGGER server_threads_set_updated_at ON server_threads;
CREATE TRIGGER server_threads_set_updated_at
    BEFORE UPDATE ON server_threads
    FOR EACH ROW
    WHEN (NEW.latest_message_at IS NOT DISTINCT FROM OLD.latest_message_at)
    EXECUTE FUNCTION set_updated_at();

UPDATE server_threads t
SET latest_message_at = latest.created_at
FROM (
    SELECT text_channel_id, max(created_at) AS created_at
    FROM messages
    GROUP BY text_channel_id
) latest
WHERE latest.text_channel_id = t.text_channel_id;
