-- A linked account is a user with a login that lets another user of the same
-- host, its manager, log in as them. A manager can't be deleted while they
-- have any, since that could leave accounts that nobody can log in to.
ALTER TABLE logins
    ADD COLUMN manager_name TEXT,
    ADD CONSTRAINT logins_manager_fkey
        FOREIGN KEY (manager_name, user_host)
        REFERENCES users (name, host),
    DROP CONSTRAINT logins_kind_check,
    ADD CONSTRAINT logins_kind_check CHECK (
        num_nonnulls(password_hash, token_hash, manager_name) = 1
        AND CASE kind
            WHEN 'password' THEN password_hash IS NOT NULL
            WHEN 'api_token' THEN token_hash IS NOT NULL
            WHEN 'manager' THEN manager_name IS NOT NULL
            ELSE FALSE
        END
    );

CREATE UNIQUE INDEX idx_logins_manager
    ON logins (manager_name, user_host, user_name);
