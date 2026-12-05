-- Message pages order by time, then ID for messages that share a time.
DROP INDEX idx_messages_text_channel_id_created_at;
CREATE INDEX idx_messages_text_channel_id_created_at_id
    ON messages (text_channel_id, created_at, id);
