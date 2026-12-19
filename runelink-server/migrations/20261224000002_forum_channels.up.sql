-- Forums own a text channel, as text channels do, which holds only the starter
-- messages of their threads, the posts.
ALTER TABLE server_channels
    DROP CONSTRAINT server_channels_kind_check,
    ADD CONSTRAINT server_channels_kind_check
        CHECK (kind IN ('text', 'category', 'forum')),
    DROP CONSTRAINT server_channels_text_channel_check,
    ADD CONSTRAINT server_channels_text_channel_check
        CHECK ((kind <> 'category') = (text_channel_id IS NOT NULL));
