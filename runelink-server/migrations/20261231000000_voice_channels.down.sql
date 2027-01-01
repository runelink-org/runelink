DELETE FROM server_channels WHERE kind = 'voice';
DROP TRIGGER server_channels_delete_voice_channel ON server_channels;
DROP FUNCTION delete_owned_voice_channel();
ALTER TABLE server_channels
    DROP CONSTRAINT server_channels_kind_check,
    ADD CONSTRAINT server_channels_kind_check
        CHECK (kind IN ('text', 'category', 'forum', 'document')),
    DROP COLUMN voice_channel_id;
DROP TABLE voice_channels;
