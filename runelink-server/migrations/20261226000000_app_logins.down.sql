-- Apps are disconnected.
DELETE FROM logins WHERE kind = 'app';

DROP INDEX idx_logins_app;

ALTER TABLE logins
    DROP CONSTRAINT logins_kind_check,
    DROP COLUMN client_id,
    ADD CONSTRAINT logins_kind_check CHECK (
        num_nonnulls(password_hash, token_hash, manager_name) = 1
        AND CASE kind
            WHEN 'password' THEN password_hash IS NOT NULL
            WHEN 'api_token' THEN token_hash IS NOT NULL
            WHEN 'manager' THEN manager_name IS NOT NULL
            ELSE FALSE
        END
    );
