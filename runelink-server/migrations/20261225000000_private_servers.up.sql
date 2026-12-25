CREATE TYPE server_visibility AS ENUM ('public', 'private');

-- Servers from before this were open to everyone. New ones always say.
ALTER TABLE servers
    ADD COLUMN visibility server_visibility NOT NULL DEFAULT 'public',
    ADD COLUMN discoverable BOOLEAN NOT NULL DEFAULT TRUE;
ALTER TABLE servers
    ALTER COLUMN visibility DROP DEFAULT,
    ALTER COLUMN discoverable DROP DEFAULT;

ALTER TABLE cached_remote_servers
    ADD COLUMN visibility server_visibility NOT NULL DEFAULT 'public',
    ADD COLUMN discoverable BOOLEAN NOT NULL DEFAULT TRUE;
ALTER TABLE cached_remote_servers
    ALTER COLUMN visibility DROP DEFAULT,
    ALTER COLUMN discoverable DROP DEFAULT;

-- Users here are not foreign keys, so that invites can name users this host
-- has not seen, and so that the record outlives deleted users.
CREATE TABLE server_invites (
    code TEXT PRIMARY KEY,
    server_id UUID NOT NULL
        REFERENCES servers (id)
        ON DELETE CASCADE,
    -- The only user who can use it, if it is for one
    user_name TEXT,
    user_host TEXT,
    -- Unlimited if null
    max_uses INTEGER CHECK (max_uses > 0),
    creator_name TEXT NOT NULL,
    creator_host TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    -- Never if null
    expires_at TIMESTAMPTZ,
    revoked_at TIMESTAMPTZ,
    CHECK ((user_name IS NULL) = (user_host IS NULL)),
    CHECK (user_name IS NULL OR max_uses = 1)
);

CREATE INDEX idx_server_invites_server_id
    ON server_invites (server_id, created_at);

CREATE TABLE server_invite_uses (
    invite_code TEXT NOT NULL
        REFERENCES server_invites (code)
        ON DELETE CASCADE,
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    used_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX idx_server_invite_uses_invite_code
    ON server_invite_uses (invite_code, used_at);

CREATE TABLE server_bans (
    server_id UUID NOT NULL
        REFERENCES servers (id)
        ON DELETE CASCADE,
    host TEXT NOT NULL,
    -- The whole host if null
    user_name TEXT,
    creator_name TEXT NOT NULL,
    creator_host TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE UNIQUE INDEX idx_server_bans_target
    ON server_bans (server_id, host, COALESCE(user_name, ''));

-- Servers on other hosts that local users asked to join or create, whose
-- memberships this host therefore accepts. A server being created has no ID
-- yet.
CREATE TABLE pending_remote_joins (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    server_host TEXT NOT NULL,
    server_id UUID,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    FOREIGN KEY (user_name, user_host)
        REFERENCES users (name, host)
        ON DELETE CASCADE
);

CREATE INDEX idx_pending_remote_joins_user
    ON pending_remote_joins (user_name, user_host, server_host);
