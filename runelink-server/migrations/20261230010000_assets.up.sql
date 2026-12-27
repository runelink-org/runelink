CREATE FUNCTION utc_today() RETURNS DATE AS $$
    SELECT (NOW() AT TIME ZONE 'UTC')::DATE;
$$ LANGUAGE sql STABLE;

-- Asset stores hold the files of a channel. Every server channel except for
-- categories owns one, as does every DM channel. Threads use their parent
-- channel's.
CREATE TABLE asset_stores (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    server_channel_id UUID UNIQUE
        REFERENCES server_channels (id) ON DELETE CASCADE,
    dm_channel_id UUID UNIQUE
        REFERENCES dm_channels (id) ON DELETE CASCADE,
    -- A limit that a host admin set, or NULL for no limit
    max_total_bytes BIGINT,
    CONSTRAINT asset_stores_owner_check
        CHECK (num_nonnulls(server_channel_id, dm_channel_id) = 1)
);

INSERT INTO asset_stores (server_channel_id)
    SELECT id FROM server_channels WHERE kind <> 'category';
INSERT INTO asset_stores (dm_channel_id) SELECT id FROM dm_channels;

-- Each asset's file is named by its ID.
CREATE TABLE assets (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    asset_store_id UUID NOT NULL
        REFERENCES asset_stores (id) ON DELETE CASCADE,
    uploader_name TEXT,
    uploader_host TEXT,
    -- The message it was uploaded with, and is deleted with. Other messages
    -- may have it attached too. Without one, it is deleted soon after it was
    -- uploaded.
    message_id UUID REFERENCES messages (id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    content_type TEXT NOT NULL,
    size BIGINT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- When its upload was completed. Until then, it can't be used.
    completed_at TIMESTAMPTZ,
    CONSTRAINT assets_uploader_fkey
        FOREIGN KEY (uploader_name, uploader_host)
        REFERENCES users (name, host)
        ON DELETE SET NULL,
    CONSTRAINT assets_size_check CHECK (size >= 0)
);

CREATE INDEX idx_assets_asset_store_id ON assets (asset_store_id);
CREATE INDEX idx_assets_uploader ON assets (uploader_name, uploader_host);
CREATE INDEX idx_assets_message_id ON assets (message_id)
    WHERE message_id IS NOT NULL;
CREATE INDEX idx_assets_unattached
    ON assets (COALESCE(completed_at, created_at))
    WHERE message_id IS NULL;

-- How much users can upload, and did today. Only those who uploaded something
-- or have their own limits are in it.
CREATE TABLE user_asset_limits (
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    -- Limits that a host admin set, or NULL for the host's defaults
    max_asset_bytes BIGINT,
    max_daily_upload_bytes BIGINT,
    -- What they uploaded on a day in UTC, which counts as 0 on any other
    uploaded_bytes BIGINT NOT NULL DEFAULT 0,
    uploaded_on DATE NOT NULL DEFAULT utc_today(),
    PRIMARY KEY (user_name, user_host),
    FOREIGN KEY (user_name, user_host)
        REFERENCES users (name, host)
        ON DELETE CASCADE
);

-- Files left to delete from storage. A trigger adds them, since most assets
-- are deleted with their channel or thread, and in the same transaction, so
-- that none are forgotten if the host stops.
CREATE TABLE deleted_asset_files (
    asset_id UUID PRIMARY KEY
);

CREATE FUNCTION queue_deleted_asset_file()
    RETURNS TRIGGER AS $$
BEGIN
    INSERT INTO deleted_asset_files (asset_id) VALUES (OLD.id);
    RETURN OLD;
END;
$$ LANGUAGE plpgsql;

CREATE TRIGGER assets_queue_deleted_file
    AFTER DELETE ON assets
    FOR EACH ROW
    EXECUTE FUNCTION queue_deleted_asset_file();

-- The IDs of a message's assets, as a JSON list in the order they are shown.
ALTER TABLE messages ADD COLUMN attachments JSONB;

-- The asset store that a text channel's messages use, or NULL if the text
-- channel is gone.
CREATE FUNCTION text_channel_asset_store_id(text_channel UUID)
    RETURNS UUID AS $$
    SELECT s.id
    FROM text_channels t
    LEFT JOIN server_threads h ON h.text_channel_id = t.id
    LEFT JOIN server_channels c
        ON c.text_channel_id = t.id OR c.id = h.parent_channel_id
    LEFT JOIN dm_channels d ON d.text_channel_id = t.id
    JOIN asset_stores s
        ON s.server_channel_id = c.id OR s.dm_channel_id = d.id
    WHERE t.id = text_channel;
$$ LANGUAGE sql STABLE;
