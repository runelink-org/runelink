-- Keys are kept for the life of the message, including after deletion, so a
-- late retry can't create it again.
ALTER TABLE messages ADD COLUMN idempotency_key UUID UNIQUE;
