-- Nobody can log in to linked accounts without other logins after this.
DELETE FROM logins WHERE kind = 'manager';

-- This also drops the foreign key and index on the manager, and the check.
ALTER TABLE logins
    DROP COLUMN manager_name,
    ADD CONSTRAINT logins_kind_check CHECK (
        kind = 'password'
            AND password_hash IS NOT NULL AND token_hash IS NULL
        OR kind = 'api_token'
            AND password_hash IS NULL AND token_hash IS NOT NULL
    );
