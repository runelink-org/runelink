-- Fills a host's new database. perf.host names the host, and perf.servers is
-- how many servers it gets. On the home host, which has the measured user
-- alice, everyone has alice's password.
SET LOCAL synchronous_commit = off;

CREATE FUNCTION pg_temp.server_id(n INT) RETURNS UUID LANGUAGE sql AS
    $$ SELECT ('00000000-0000-4000-8000-' || lpad(n::TEXT, 12, '0'))::UUID $$;

INSERT INTO users (name, host)
SELECT 'user' || n, current_setting('perf.host')
FROM generate_series(1, 5000) n;

INSERT INTO logins (id, user_name, user_host, kind, password_hash)
SELECT gen_random_uuid(), u.name, u.host, 'password', a.password_hash
FROM logins a, users u
WHERE a.user_name = 'alice' AND u.name <> 'alice';

-- Everyone has an API token too, which logs in faster
INSERT INTO logins (id, user_name, user_host, kind, name, token_hash)
SELECT gen_random_uuid(), name, host, 'api_token', 'perf',
    sha256(convert_to('rune_' || name, 'UTF8'))
FROM users;

INSERT INTO servers (id, title, visibility, discoverable)
SELECT pg_temp.server_id(n), 'Server ' || n, 'public', TRUE
FROM generate_series(1, current_setting('perf.servers')::INT) n;

-- Server 1 has 2000 members, and the rest have about 200 each. Alice is in
-- the first 50.
INSERT INTO server_users (user_name, user_host, server_id, role)
SELECT 'user' || n, current_setting('perf.host'), pg_temp.server_id(1),
    'member'
FROM generate_series(1, 2000) n;

INSERT INTO server_users (user_name, user_host, server_id, role)
SELECT 'user' || (s * 47 + n * 23) % 5000 + 1, current_setting('perf.host'),
    pg_temp.server_id(s), 'member'
FROM generate_series(2, current_setting('perf.servers')::INT) s,
    generate_series(1, 200) n;

INSERT INTO server_users (user_name, user_host, server_id, role)
SELECT name, host, pg_temp.server_id(n), 'member'
FROM users, generate_series(1, 50) n
WHERE name = 'alice';

-- Each server has 20 text channels
CREATE TEMP TABLE seeded AS
SELECT s.id AS server_id, n, gen_random_uuid() AS id,
    gen_random_uuid() AS text_channel_id
FROM servers s, generate_series(1, 20) n;

INSERT INTO text_channels SELECT text_channel_id FROM seeded;

INSERT INTO server_channels (
    id, server_id, title, kind, text_channel_id, position
)
SELECT id, server_id, 'channel-' || n, 'text', text_channel_id, n
FROM seeded;

INSERT INTO asset_stores (server_channel_id) SELECT id FROM seeded;

-- Each server's first channel has 10 threads
CREATE TEMP TABLE seeded_threads AS
SELECT server_id, id AS parent_channel_id, t AS n,
    gen_random_uuid() AS text_channel_id
FROM seeded, generate_series(1, 10) t
WHERE n = 1;

INSERT INTO text_channels SELECT text_channel_id FROM seeded_threads;

INSERT INTO server_threads (
    server_id, parent_channel_id, text_channel_id, title
)
SELECT server_id, parent_channel_id, text_channel_id, 'Thread ' || n
FROM seeded_threads;

-- Alice has 50 group DMs
CREATE TEMP TABLE seeded_dms AS
SELECT gen_random_uuid() AS id, gen_random_uuid() AS text_channel_id, n,
    host AS user_host
FROM users, generate_series(1, 50) n
WHERE name = 'alice';

INSERT INTO text_channels SELECT text_channel_id FROM seeded_dms;

INSERT INTO dm_channels (id, kind, text_channel_id)
SELECT id, 'group', text_channel_id FROM seeded_dms;

INSERT INTO asset_stores (dm_channel_id) SELECT id FROM seeded_dms;

INSERT INTO dm_channel_members (dm_channel_id, user_name, user_host, role)
SELECT id, name, user_host, 'member'
FROM seeded_dms, unnest(ARRAY['alice', 'user' || n, 'user' || n + 1]) name;

-- 50 messages in every text channel, and 100,000 in channel 1 of server 1
INSERT INTO messages (
    text_channel_id, author_name, author_host, body, created_at, updated_at
)
SELECT text_channel_id, 'user' || n % 40 + 1, current_setting('perf.host'),
    repeat('Some words in a message. ', 1 + n % 6), at, at
FROM (
    SELECT id AS text_channel_id, n
    FROM text_channels, generate_series(1, 50) n
    UNION ALL
    SELECT text_channel_id, i
    FROM seeded, generate_series(51, 100000) i
    WHERE server_id = pg_temp.server_id(1) AND n = 1
) channel, LATERAL (SELECT now() - n * INTERVAL '1 minute' AS at) time;

-- Alice has read up to the 10th latest message of every channel
INSERT INTO read_positions (
    user_name, user_host, text_channel_id, server_id, message_id,
    message_created_at
)
SELECT u.user_name, u.user_host, c.text_channel_id, c.server_id, m.id,
    m.created_at
FROM server_users u
JOIN server_channels c ON c.server_id = u.server_id
CROSS JOIN LATERAL (
    SELECT id, created_at
    FROM messages
    WHERE text_channel_id = c.text_channel_id
    ORDER BY created_at DESC, id DESC
    OFFSET 9 LIMIT 1
) m
WHERE u.user_name = 'alice';

DROP TABLE seeded, seeded_threads, seeded_dms;
