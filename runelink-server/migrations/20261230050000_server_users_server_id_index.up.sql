-- Finds the members of a server, and who shares one with a user, which the
-- primary key can't since it starts with the user.
CREATE INDEX idx_server_users_server_id ON server_users (server_id);
