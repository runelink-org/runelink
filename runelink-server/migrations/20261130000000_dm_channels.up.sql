-- DM channels are owned by a single host, which need not be the home host of
-- any member. Each owns a text channel for its messages. A one-to-one DM
-- channel's members never change, so it names its two users, which stay even
-- once a user is deleted.

CREATE TYPE dm_channel_role AS ENUM ('member', 'admin');

CREATE TABLE dm_channels (
    id UUID PRIMARY KEY,
    kind TEXT NOT NULL,
    title TEXT,
    user_refs JSONB,
    text_channel_id UUID NOT NULL REFERENCES text_channels (id),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT dm_channels_kind_check
        CHECK (kind IN ('one_to_one', 'group')),
    -- Only groups have titles
    CONSTRAINT dm_channels_title_check
        CHECK (kind = 'group' OR title IS NULL),
    CONSTRAINT dm_channels_user_refs_check
        CHECK ((kind = 'one_to_one') = (user_refs IS NOT NULL)),
    CONSTRAINT dm_channels_text_channel_id_key UNIQUE (text_channel_id)
);

-- Deleting a DM channel also deletes its text channel and messages.
CREATE TRIGGER dm_channels_delete_text_channel
    AFTER DELETE ON dm_channels
    FOR EACH ROW
    EXECUTE FUNCTION delete_owned_text_channel();

CREATE TRIGGER dm_channels_set_updated_at
    BEFORE UPDATE ON dm_channels
    FOR EACH ROW
    EXECUTE FUNCTION set_updated_at();

-- Members of local DM channels, from any host. They are removed through their
-- DM channel actors, so deleting a user who still has any is refused rather
-- than cascading.
CREATE TABLE dm_channel_members (
    dm_channel_id UUID NOT NULL REFERENCES dm_channels (id) ON DELETE CASCADE,
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    role dm_channel_role NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (dm_channel_id, user_name, user_host),
    CONSTRAINT dm_channel_members_user_fkey
        FOREIGN KEY (user_name, user_host)
        REFERENCES users (name, host)
        ON DELETE RESTRICT
);

CREATE INDEX idx_dm_channel_members_user
    ON dm_channel_members (user_name, user_host);

CREATE TRIGGER dm_channel_members_set_updated_at
    BEFORE UPDATE ON dm_channel_members
    FOR EACH ROW
    EXECUTE FUNCTION set_updated_at();

-- DM channels on other hosts that local users are in, and their memberships.
-- Owning hosts have memberships cached before they announce them, and until
-- then they are not announced: their users neither see nor hear from them.
CREATE TABLE cached_remote_dm_channels (
    host TEXT NOT NULL,
    id UUID NOT NULL,
    kind TEXT NOT NULL,
    title TEXT,
    user_refs JSONB,
    text_channel_id UUID NOT NULL,
    remote_created_at TIMESTAMPTZ NOT NULL,
    remote_updated_at TIMESTAMPTZ NOT NULL,
    synced_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (host, id),
    CONSTRAINT cached_remote_dm_channels_kind_check
        CHECK (kind IN ('one_to_one', 'group')),
    CONSTRAINT cached_remote_dm_channels_title_check
        CHECK (kind = 'group' OR title IS NULL),
    CONSTRAINT cached_remote_dm_channels_user_refs_check
        CHECK ((kind = 'one_to_one') = (user_refs IS NOT NULL))
);

CREATE TABLE user_remote_dm_channel_memberships (
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    remote_dm_channel_host TEXT NOT NULL,
    remote_dm_channel_id UUID NOT NULL,
    role dm_channel_role NOT NULL,
    announced BOOLEAN NOT NULL,
    remote_created_at TIMESTAMPTZ NOT NULL,
    remote_updated_at TIMESTAMPTZ NOT NULL,
    synced_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (
        user_name, user_host, remote_dm_channel_host, remote_dm_channel_id
    ),
    CONSTRAINT user_remote_dm_channel_memberships_user_fkey
        FOREIGN KEY (user_name, user_host)
        REFERENCES users (name, host)
        ON DELETE CASCADE,
    CONSTRAINT user_remote_dm_channel_memberships_dm_channel_fkey
        FOREIGN KEY (remote_dm_channel_host, remote_dm_channel_id)
        REFERENCES cached_remote_dm_channels (host, id)
        ON DELETE CASCADE
);

CREATE INDEX idx_user_remote_dm_channel_memberships_dm_channel
    ON user_remote_dm_channel_memberships (
        remote_dm_channel_host, remote_dm_channel_id
    );
