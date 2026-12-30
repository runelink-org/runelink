ALTER TABLE messages
    DROP COLUMN displayed_created_at,
    DROP COLUMN profile_id;
DROP TABLE profiles;
