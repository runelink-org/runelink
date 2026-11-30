DROP TABLE user_remote_dm_channel_memberships;
DROP TABLE cached_remote_dm_channels;
DROP TABLE dm_channel_members;
-- Deleting DM channels deletes their text channels too.
DELETE FROM dm_channels;
DROP TABLE dm_channels;
DROP TYPE dm_channel_role;
