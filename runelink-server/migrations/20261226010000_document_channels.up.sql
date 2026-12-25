-- Document channels hold a single text instead of messages. It has a table of
-- its own so that listing channels doesn't read it.
ALTER TABLE server_channels
    DROP CONSTRAINT server_channels_kind_check,
    ADD CONSTRAINT server_channels_kind_check
        CHECK (kind IN ('text', 'category', 'forum', 'document')),
    DROP CONSTRAINT server_channels_text_channel_check,
    ADD CONSTRAINT server_channels_text_channel_check
        CHECK ((kind IN ('text', 'forum')) = (text_channel_id IS NOT NULL));

CREATE TABLE documents (
    channel_id UUID PRIMARY KEY
        REFERENCES server_channels (id) ON DELETE CASCADE,
    body TEXT NOT NULL,
    -- Unlike the channel's, not changed by moving or renaming it
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
