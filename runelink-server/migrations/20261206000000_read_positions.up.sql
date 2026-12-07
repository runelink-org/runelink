-- Read positions: the latest message each home user has read in a text
-- channel. Each one references the user's membership of the server or DM
-- channel that owns its text channel, so that leaving, deleting the owner, or
-- deleting the user drops it too.

-- In text channels on this host
CREATE TABLE read_positions (
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    text_channel_id UUID NOT NULL
        REFERENCES text_channels (id)
        ON DELETE CASCADE,
    server_id UUID,
    dm_channel_id UUID,
    message_id UUID NOT NULL,
    message_created_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_name, user_host, text_channel_id),
    CONSTRAINT read_positions_owner_check
        CHECK ((server_id IS NULL) <> (dm_channel_id IS NULL)),
    CONSTRAINT read_positions_server_membership_fkey
        FOREIGN KEY (user_name, user_host, server_id)
        REFERENCES server_users (user_name, user_host, server_id)
        ON DELETE CASCADE,
    CONSTRAINT read_positions_dm_channel_membership_fkey
        FOREIGN KEY (dm_channel_id, user_name, user_host)
        REFERENCES dm_channel_members (dm_channel_id, user_name, user_host)
        ON DELETE CASCADE
);

CREATE INDEX idx_read_positions_text_channel_id
    ON read_positions (text_channel_id);

CREATE TRIGGER read_positions_set_updated_at
    BEFORE UPDATE ON read_positions
    FOR EACH ROW
    EXECUTE FUNCTION set_updated_at();

-- In text channels on other hosts, which also keep the server channel that
-- owns the text channel, so that its deletion drops them.
CREATE TABLE remote_read_positions (
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    text_channel_host TEXT NOT NULL,
    text_channel_id UUID NOT NULL,
    server_id UUID,
    channel_id UUID,
    dm_channel_id UUID,
    message_id UUID NOT NULL,
    message_created_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_name, user_host, text_channel_host, text_channel_id),
    CONSTRAINT remote_read_positions_owner_check
        CHECK (
            (server_id IS NOT NULL AND channel_id IS NOT NULL
                AND dm_channel_id IS NULL)
            OR (server_id IS NULL AND channel_id IS NULL
                AND dm_channel_id IS NOT NULL)
        ),
    CONSTRAINT remote_read_positions_server_membership_fkey
        FOREIGN KEY (user_name, user_host, text_channel_host, server_id)
        REFERENCES user_remote_server_memberships (
            user_name, user_host, remote_server_host, remote_server_id
        )
        ON DELETE CASCADE,
    CONSTRAINT remote_read_positions_dm_channel_membership_fkey
        FOREIGN KEY (user_name, user_host, text_channel_host, dm_channel_id)
        REFERENCES user_remote_dm_channel_memberships (
            user_name, user_host, remote_dm_channel_host, remote_dm_channel_id
        )
        ON DELETE CASCADE
);

CREATE INDEX idx_remote_read_positions_channel
    ON remote_read_positions (text_channel_host, server_id, channel_id);

CREATE TRIGGER remote_read_positions_set_updated_at
    BEFORE UPDATE ON remote_read_positions
    FOR EACH ROW
    EXECUTE FUNCTION set_updated_at();

-- Hosts that users on this host are in servers or DM channels of, which they
-- ask once for the latest message in each text channel there as of now, to
-- start at it.
CREATE TABLE read_position_backfills (
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    host TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_name, user_host, host),
    CONSTRAINT read_position_backfills_user_fkey
        FOREIGN KEY (user_name, user_host)
        REFERENCES local_accounts (user_name, user_host)
        ON DELETE CASCADE
);

INSERT INTO read_position_backfills (user_name, user_host, host)
SELECT m.user_name, m.user_host, m.host
FROM (
    SELECT user_name, user_host, remote_server_host AS host
    FROM user_remote_server_memberships
    UNION
    SELECT user_name, user_host, remote_dm_channel_host
    FROM user_remote_dm_channel_memberships
) m
JOIN local_accounts a
    ON a.user_name = m.user_name AND a.user_host = m.user_host;

-- Existing members of servers and DM channels on this host start at each text
-- channel's latest message, as new members do.
INSERT INTO read_positions (
    user_name, user_host, text_channel_id, server_id, dm_channel_id,
    message_id, message_created_at
)
SELECT m.user_name, m.user_host, m.text_channel_id, m.server_id,
    m.dm_channel_id, latest.id, latest.created_at
FROM (
    SELECT u.user_name, u.user_host, c.text_channel_id, u.server_id,
        NULL::UUID AS dm_channel_id
    FROM server_users u
    JOIN server_channels c ON c.server_id = u.server_id
    WHERE c.text_channel_id IS NOT NULL
    UNION ALL
    SELECT u.user_name, u.user_host, d.text_channel_id, NULL, d.id
    FROM dm_channel_members u
    JOIN dm_channels d ON d.id = u.dm_channel_id
) m
JOIN local_accounts a
    ON a.user_name = m.user_name AND a.user_host = m.user_host
CROSS JOIN LATERAL (
    SELECT id, created_at
    FROM messages
    WHERE text_channel_id = m.text_channel_id
    ORDER BY created_at DESC, id DESC
    LIMIT 1
) latest;
