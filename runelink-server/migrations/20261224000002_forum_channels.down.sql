-- Deleting forums deletes their threads and text channels too.
DELETE FROM server_channels WHERE kind = 'forum';
ALTER TABLE server_channels
    DROP CONSTRAINT server_channels_text_channel_check,
    ADD CONSTRAINT server_channels_text_channel_check
        CHECK ((kind = 'text') = (text_channel_id IS NOT NULL)),
    DROP CONSTRAINT server_channels_kind_check,
    ADD CONSTRAINT server_channels_kind_check
        CHECK (kind IN ('text', 'category'));
