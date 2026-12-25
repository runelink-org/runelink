DROP TABLE pending_remote_joins;
DROP TABLE server_bans;
DROP TABLE server_invite_uses;
DROP TABLE server_invites;

ALTER TABLE cached_remote_servers
    DROP COLUMN discoverable,
    DROP COLUMN visibility;
ALTER TABLE servers
    DROP COLUMN discoverable,
    DROP COLUMN visibility;

DROP TYPE server_visibility;
