-- Apps that a user connected with OAuth, which are identified by the URL of
-- their client ID metadata document.
ALTER TABLE logins
    ADD COLUMN client_id TEXT,
    DROP CONSTRAINT logins_kind_check,
    ADD CONSTRAINT logins_kind_check CHECK (
        num_nonnulls(password_hash, token_hash, manager_name, client_id) = 1
        AND CASE kind
            WHEN 'password' THEN password_hash IS NOT NULL
            WHEN 'api_token' THEN token_hash IS NOT NULL
            WHEN 'manager' THEN manager_name IS NOT NULL
            WHEN 'app' THEN client_id IS NOT NULL
            ELSE FALSE
        END
    );

CREATE UNIQUE INDEX idx_logins_app ON logins (user_name, user_host, client_id)
    WHERE kind = 'app';
