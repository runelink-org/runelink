DROP TABLE remote_read_marks;
DROP TABLE read_marks;

DELETE FROM remote_read_positions WHERE message_id IS NULL;
ALTER TABLE remote_read_positions
    DROP CONSTRAINT remote_read_positions_message_check,
    ALTER COLUMN message_id SET NOT NULL,
    ALTER COLUMN message_created_at SET NOT NULL;

DELETE FROM read_positions WHERE message_id IS NULL;
ALTER TABLE read_positions
    DROP CONSTRAINT read_positions_message_check,
    ALTER COLUMN message_id SET NOT NULL,
    ALTER COLUMN message_created_at SET NOT NULL;
