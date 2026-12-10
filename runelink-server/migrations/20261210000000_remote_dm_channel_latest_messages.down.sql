DROP INDEX idx_cached_remote_dm_channels_host_text_channel_id;
ALTER TABLE cached_remote_dm_channels
    DROP COLUMN latest_message_created_at;
