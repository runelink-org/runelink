-- API tokens are lost, and users without a password can't log in afterwards.
CREATE TABLE local_accounts (
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    password_hash TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_name, user_host),
    CONSTRAINT local_accounts_user_fkey
        FOREIGN KEY (user_name, user_host)
        REFERENCES users (name, host)
        ON DELETE CASCADE
);

CREATE TRIGGER local_accounts_set_updated_at
    BEFORE UPDATE ON local_accounts
    FOR EACH ROW
    EXECUTE FUNCTION set_updated_at();

INSERT INTO local_accounts (user_name, user_host, password_hash, created_at)
SELECT user_name, user_host, password_hash, created_at
FROM logins
WHERE kind = 'password';

DELETE FROM read_position_backfills b
WHERE NOT EXISTS (
    SELECT 1
    FROM local_accounts a
    WHERE a.user_name = b.user_name AND a.user_host = b.user_host
);

ALTER TABLE read_position_backfills
    DROP CONSTRAINT read_position_backfills_user_fkey,
    ADD CONSTRAINT read_position_backfills_user_fkey
        FOREIGN KEY (user_name, user_host)
        REFERENCES local_accounts (user_name, user_host)
        ON DELETE CASCADE;

ALTER TABLE refresh_tokens
    ADD COLUMN user_name TEXT,
    ADD COLUMN user_host TEXT,
    ADD COLUMN client_id TEXT,
    ADD COLUMN revoked BOOLEAN NOT NULL DEFAULT FALSE;

UPDATE refresh_tokens t
SET user_name = l.user_name,
    user_host = l.user_host,
    client_id = s.client_id
FROM sessions s
JOIN logins l ON l.id = s.login_id
WHERE s.id = t.session_id;

ALTER TABLE refresh_tokens
    DROP COLUMN session_id,
    ALTER COLUMN user_name SET NOT NULL,
    ALTER COLUMN user_host SET NOT NULL,
    ALTER COLUMN client_id SET NOT NULL,
    ADD CONSTRAINT refresh_tokens_user_fkey
        FOREIGN KEY (user_name, user_host)
        REFERENCES users (name, host)
        ON DELETE CASCADE;

CREATE INDEX idx_refresh_tokens_user
    ON refresh_tokens (user_name, user_host);

DROP TABLE sessions;
DROP TABLE logins;
