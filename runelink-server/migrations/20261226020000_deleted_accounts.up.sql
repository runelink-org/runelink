-- Which of the accounts that had a name was deleted, by when it was created.
-- That isn't known for earlier deletions, which only keep reserving their
-- names.
ALTER TABLE deleted_users ADD COLUMN created_at TIMESTAMPTZ;
UPDATE deleted_users SET created_at = deleted_at;
ALTER TABLE deleted_users
    DROP CONSTRAINT deleted_users_pkey,
    ADD PRIMARY KEY (name, host, created_at);
