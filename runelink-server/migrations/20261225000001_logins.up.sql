-- The ways that each user of this host can log in. Deleting one also ends the
-- sessions that it started. A login with a manager lets another user of the same
-- host log in as the user, and makes this a linked account of theirs. A manager
-- can't be deleted while they have any, since that could leave accounts that
-- nobody can log in to.
CREATE TABLE logins (
    id UUID PRIMARY KEY,
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    kind TEXT NOT NULL,
    name TEXT,
    password_hash TEXT,
    -- SHA-256, as tokens are random enough not to need a slow hash
    token_hash BYTEA UNIQUE,
    manager_name TEXT,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    last_used_at TIMESTAMPTZ,
    expires_at TIMESTAMPTZ,
    CONSTRAINT logins_kind_check CHECK (
        num_nonnulls(password_hash, token_hash, manager_name) = 1
        AND CASE kind
            WHEN 'password' THEN password_hash IS NOT NULL
            WHEN 'api_token' THEN token_hash IS NOT NULL
            WHEN 'manager' THEN manager_name IS NOT NULL
            ELSE FALSE
        END
    ),
    CONSTRAINT logins_user_fkey
        FOREIGN KEY (user_name, user_host)
        REFERENCES users (name, host)
        ON DELETE CASCADE,
    CONSTRAINT logins_manager_fkey
        FOREIGN KEY (manager_name, user_host)
        REFERENCES users (name, host)
);

CREATE INDEX idx_logins_user ON logins (user_name, user_host);

CREATE UNIQUE INDEX idx_logins_password ON logins (user_name, user_host)
    WHERE kind = 'password';

CREATE UNIQUE INDEX idx_logins_manager
    ON logins (manager_name, user_host, user_name);

INSERT INTO logins (
    id, user_name, user_host, kind, password_hash, created_at
)
SELECT gen_random_uuid(), user_name, user_host, 'password', password_hash,
    created_at
FROM local_accounts;

-- Clients that are logged in, and stay so by refreshing.
CREATE TABLE sessions (
    id UUID PRIMARY KEY,
    login_id UUID NOT NULL REFERENCES logins (id) ON DELETE CASCADE,
    client_id TEXT NOT NULL,
    name TEXT,
    created_at TIMESTAMPTZ NOT NULL,
    last_used_at TIMESTAMPTZ NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE INDEX idx_sessions_login ON sessions (login_id);

-- Clients choose a random client ID each time they log in, so a user's refresh
-- tokens with the same one belong to the same session. Those that sent none
-- share 'default', and so become one session.
INSERT INTO sessions (
    id, login_id, client_id, created_at, last_used_at, expires_at
)
SELECT gen_random_uuid(), l.id, t.client_id, MIN(t.issued_at),
    MAX(t.issued_at), MAX(t.expires_at)
FROM refresh_tokens t
JOIN logins l ON l.user_name = t.user_name AND l.user_host = t.user_host
WHERE NOT t.revoked AND t.expires_at > NOW()
GROUP BY l.id, t.client_id;

ALTER TABLE refresh_tokens
    ADD COLUMN session_id UUID REFERENCES sessions (id) ON DELETE CASCADE;

UPDATE refresh_tokens t
SET session_id = s.id
FROM sessions s
JOIN logins l ON l.id = s.login_id
WHERE l.user_name = t.user_name
    AND l.user_host = t.user_host
    AND s.client_id = t.client_id
    AND NOT t.revoked
    AND t.expires_at > NOW();

DELETE FROM refresh_tokens WHERE session_id IS NULL;

-- This also drops the foreign key and index on the user.
ALTER TABLE refresh_tokens
    ALTER COLUMN session_id SET NOT NULL,
    DROP COLUMN user_name,
    DROP COLUMN user_host,
    DROP COLUMN client_id,
    DROP COLUMN revoked;

CREATE INDEX idx_refresh_tokens_session ON refresh_tokens (session_id);

ALTER TABLE read_position_backfills
    DROP CONSTRAINT read_position_backfills_user_fkey,
    ADD CONSTRAINT read_position_backfills_user_fkey
        FOREIGN KEY (user_name, user_host)
        REFERENCES users (name, host)
        ON DELETE CASCADE;

DROP TABLE local_accounts;
