CREATE TABLE message_reactions (
    message_id UUID NOT NULL REFERENCES messages (id) ON DELETE CASCADE,
    emoji TEXT NOT NULL,
    user_name TEXT NOT NULL,
    user_host TEXT NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (message_id, emoji, user_name, user_host),
    FOREIGN KEY (user_name, user_host)
        REFERENCES users (name, host)
        ON DELETE CASCADE
);

CREATE INDEX idx_message_reactions_user
    ON message_reactions (user_name, user_host);

-- When a message's reactions last changed, which doesn't edit the message, or
-- NULL if it never had any.
ALTER TABLE messages ADD COLUMN reactions_updated_at TIMESTAMPTZ;
