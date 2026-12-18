DROP INDEX idx_remote_read_positions_thread;
-- Positions in remote threads would otherwise outlive them.
DELETE FROM remote_read_positions WHERE thread_id IS NOT NULL;
ALTER TABLE remote_read_positions
    DROP CONSTRAINT remote_read_positions_thread_check,
    DROP COLUMN thread_id;
-- Deleting threads deletes their text channels too.
DELETE FROM server_threads;
DROP TABLE server_threads;
