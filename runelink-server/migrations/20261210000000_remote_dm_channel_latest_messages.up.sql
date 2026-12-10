-- When the latest known message in each cached remote DM channel was
-- created, from relayed messages and read position summaries, so that DM
-- channels can be listed by their latest message as local ones are
ALTER TABLE cached_remote_dm_channels
    ADD COLUMN latest_message_created_at TIMESTAMPTZ;

-- Messages are relayed by their text channel
CREATE INDEX idx_cached_remote_dm_channels_host_text_channel_id
    ON cached_remote_dm_channels (host, text_channel_id);
