-- Threads: conversations beneath a parent server channel, outside the
-- category tree, each owning a text channel of its own.
CREATE TABLE server_threads (
    id UUID PRIMARY KEY DEFAULT gen_random_uuid(),
    server_id UUID NOT NULL
        REFERENCES servers (id)
        ON DELETE CASCADE,
    -- Parent kinds and starter messages are validated by the application.
    parent_channel_id UUID NOT NULL,
    text_channel_id UUID NOT NULL UNIQUE
        REFERENCES text_channels (id),
    -- The message in the parent's text channel that the thread started from,
    -- which can start only one thread. Kinds of parents other than text
    -- channels may start threads without one.
    starter_message_id UUID UNIQUE
        REFERENCES messages (id)
        ON DELETE SET NULL,
    title TEXT,
    creator_name TEXT,
    creator_host TEXT,
    metadata JSONB,
    archived_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT server_threads_parent_fkey
        FOREIGN KEY (server_id, parent_channel_id)
        REFERENCES server_channels (server_id, id)
        ON DELETE CASCADE,
    CONSTRAINT server_threads_creator_fkey
        FOREIGN KEY (creator_name, creator_host)
        REFERENCES users (name, host)
        ON DELETE SET NULL
);

CREATE INDEX idx_server_threads_parent_channel_id
    ON server_threads (parent_channel_id);

CREATE INDEX idx_server_threads_active_server_id
    ON server_threads (server_id)
    WHERE archived_at IS NULL;

-- Deleting a thread, including through its parent or server, also deletes
-- its text channel, with its messages and read positions.
CREATE TRIGGER server_threads_delete_text_channel
    AFTER DELETE ON server_threads
    FOR EACH ROW
    EXECUTE FUNCTION delete_owned_text_channel();

CREATE TRIGGER server_threads_set_updated_at
    BEFORE UPDATE ON server_threads
    FOR EACH ROW
    EXECUTE FUNCTION set_updated_at();

-- Read positions in threads on other hosts, which are their readers'
-- memberships of the threads, keep the thread so that its deletion drops
-- them. Their channel is the thread's parent.
ALTER TABLE remote_read_positions
    ADD COLUMN thread_id UUID,
    ADD CONSTRAINT remote_read_positions_thread_check
        CHECK (thread_id IS NULL OR server_id IS NOT NULL);

CREATE INDEX idx_remote_read_positions_thread
    ON remote_read_positions (text_channel_host, server_id, thread_id)
    WHERE thread_id IS NOT NULL;
