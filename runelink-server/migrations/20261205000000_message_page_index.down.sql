DROP INDEX idx_messages_text_channel_id_created_at_id;
CREATE INDEX idx_messages_text_channel_id_created_at
    ON messages (text_channel_id, created_at);
