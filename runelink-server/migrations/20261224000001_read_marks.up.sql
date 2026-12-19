-- Read positions may be at no message, as in a thread joined before it had
-- any messages.
ALTER TABLE read_positions
    ALTER COLUMN message_id DROP NOT NULL,
    ALTER COLUMN message_created_at DROP NOT NULL,
    ADD CONSTRAINT read_positions_message_check
        CHECK ((message_id IS NULL) = (message_created_at IS NULL));

ALTER TABLE remote_read_positions
    ALTER COLUMN message_id DROP NOT NULL,
    ALTER COLUMN message_created_at DROP NOT NULL,
    ADD CONSTRAINT remote_read_positions_message_check
        CHECK ((message_id IS NULL) = (message_created_at IS NULL));

-- Read marks: messages after a read position that its user read on their own.
-- They go with their position, and moving the position past them drops them.

-- In text channels on this host
CREATE TABLE read_marks (
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    text_channel_id UUID NOT NULL,
    message_id UUID NOT NULL,
    message_created_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (user_name, user_host, text_channel_id, message_id),
    CONSTRAINT read_marks_position_fkey
        FOREIGN KEY (user_name, user_host, text_channel_id)
        REFERENCES read_positions (user_name, user_host, text_channel_id)
        ON DELETE CASCADE
);

-- In text channels on other hosts
CREATE TABLE remote_read_marks (
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    text_channel_host TEXT NOT NULL,
    text_channel_id UUID NOT NULL,
    message_id UUID NOT NULL,
    message_created_at TIMESTAMPTZ NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (
        user_name, user_host, text_channel_host, text_channel_id, message_id
    ),
    CONSTRAINT remote_read_marks_position_fkey
        FOREIGN KEY (user_name, user_host, text_channel_host, text_channel_id)
        REFERENCES remote_read_positions (
            user_name, user_host, text_channel_host, text_channel_id
        )
        ON DELETE CASCADE
);
