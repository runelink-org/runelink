DROP FUNCTION text_channel_asset_store_id(UUID);
ALTER TABLE messages DROP COLUMN attachments;
DROP TABLE deleted_asset_files;
DROP TABLE user_asset_limits;
DROP FUNCTION utc_today();
DROP TABLE assets;
DROP FUNCTION queue_deleted_asset_file();
DROP TABLE asset_stores;
