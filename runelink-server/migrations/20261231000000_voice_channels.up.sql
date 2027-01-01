-- Voice channels are what calls are in. Like text channels, they have an
-- owner: a server channel of the `voice` kind.
CREATE TABLE voice_channels (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid()
);

ALTER TABLE server_channels
    ADD COLUMN voice_channel_id UUID,
    ADD CONSTRAINT server_channels_voice_channel_id_key
        UNIQUE (voice_channel_id),
    ADD CONSTRAINT server_channels_voice_channel_id_fkey
        FOREIGN KEY (voice_channel_id) REFERENCES voice_channels (id),
    DROP CONSTRAINT server_channels_kind_check,
    ADD CONSTRAINT server_channels_kind_check
        CHECK (kind IN ('text', 'category', 'forum', 'document', 'voice')),
    ADD CONSTRAINT server_channels_voice_channel_check
        CHECK ((kind = 'voice') = (voice_channel_id IS NOT NULL));

CREATE FUNCTION delete_owned_voice_channel()
    RETURNS TRIGGER AS $$
BEGIN
    DELETE FROM voice_channels WHERE id = OLD.voice_channel_id;
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER server_channels_delete_voice_channel
    AFTER DELETE ON server_channels
    FOR EACH ROW
    WHEN (OLD.voice_channel_id IS NOT NULL)
    EXECUTE FUNCTION delete_owned_voice_channel();
