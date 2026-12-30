-- Profiles that a server or DM channel shows in place of the ones of users'
-- accounts: those that members have in a server, and those that messages link
-- to.
CREATE TABLE profiles (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    server_id UUID REFERENCES servers (id) ON DELETE CASCADE,
    dm_channel_id UUID REFERENCES dm_channels (id) ON DELETE CASCADE,
    -- The member whose server profile it is, or NULL for a message profile
    user_name TEXT,
    user_host TEXT,
    display_name TEXT,
    bio TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT profiles_membership_key
        UNIQUE (server_id, user_name, user_host),
    CONSTRAINT profiles_membership_fkey
        FOREIGN KEY (user_name, user_host, server_id)
        REFERENCES server_users (user_name, user_host, server_id)
        ON DELETE CASCADE,
    CONSTRAINT profiles_owner_check
        CHECK (num_nonnulls(server_id, dm_channel_id) = 1),
    CONSTRAINT profiles_member_check CHECK (
        num_nulls(user_name, user_host) = 2
        OR (num_nulls(user_name, user_host) = 0 AND server_id IS NOT NULL)
    ),
    CONSTRAINT profiles_message_profile_check
        CHECK (user_name IS NOT NULL OR display_name IS NOT NULL)
);

CREATE INDEX idx_profiles_dm_channel_id ON profiles (dm_channel_id)
    WHERE dm_channel_id IS NOT NULL;

ALTER TABLE messages
    ADD COLUMN profile_id UUID,
    ADD COLUMN displayed_created_at TIMESTAMPTZ,
    -- Deferred, since deleting a server deletes its profiles and messages in
    -- either order
    ADD CONSTRAINT messages_profile_id_fkey
        FOREIGN KEY (profile_id) REFERENCES profiles (id)
        DEFERRABLE INITIALLY DEFERRED;

CREATE INDEX idx_messages_profile_id ON messages (profile_id)
    WHERE profile_id IS NOT NULL;
