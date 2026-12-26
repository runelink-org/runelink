DELETE FROM deleted_users d USING deleted_users later
WHERE d.name = later.name AND d.host = later.host
    AND (d.deleted_at, d.created_at) < (later.deleted_at, later.created_at);
ALTER TABLE deleted_users DROP CONSTRAINT deleted_users_pkey;
ALTER TABLE deleted_users
    DROP COLUMN created_at,
    ADD PRIMARY KEY (name, host);
