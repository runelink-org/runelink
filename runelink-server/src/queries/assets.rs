use runelink_types::{
    asset::{
        Asset, AssetId, AssetLimit, AssetStoreLimits, NewAsset,
        UserAssetLimits, UserAssetLimitsUpdate,
    },
    channel::{TextChannelId, TextChannelOwner},
    host::Host,
    message::MessageId,
    user::UserRef,
};
use sqlx::{PgConnection, PgExecutor};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    config::HostConfig,
    db::DbPool,
    error::{ApiError, ApiResult},
};

pub struct StoredAsset {
    pub asset: Asset,
    /// `None` once they are deleted.
    pub uploader: Option<UserRef>,
    /// Whether its upload was completed.
    pub is_complete: bool,
}

/// The least that a file counts towards limits, which is what small files take
/// up on most disks.
pub const MIN_COUNTED_BYTES: u64 = 4096;

/// The most that JavaScript clients read exactly, which also keeps sums of
/// sizes in the range of a `BIGINT`.
const MAX_SIZE: u64 = (1 << 53) - 1;

/// A limit that a host admin set, or the host's default.
fn limit(stored: Option<i64>, default: u64) -> AssetLimit {
    AssetLimit {
        bytes: stored.map_or(default.min(MAX_SIZE), i64::unsigned_abs),
        is_default: stored.is_none(),
    }
}

/// Fails with `NotFound` if this host doesn't know the user.
pub async fn get_user_limits(
    executor: impl PgExecutor<'_>,
    config: &HostConfig,
    user_ref: &UserRef,
) -> ApiResult<UserAssetLimits> {
    let row = sqlx::query!(
        r#"
        SELECT l.max_asset_bytes AS "max_asset_bytes?",
            l.max_daily_upload_bytes AS "max_daily_upload_bytes?",
            CASE WHEN l.uploaded_on = utc_today() THEN l.uploaded_bytes ELSE 0
                END AS "uploaded_bytes!"
        FROM users u
        LEFT JOIN user_asset_limits l
            ON l.user_name = u.name AND l.user_host = u.host
        WHERE u.name = $1 AND u.host = $2
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_one(executor)
    .await?;
    Ok(UserAssetLimits {
        file_size: limit(row.max_asset_bytes, config.max_asset_bytes),
        daily_upload: limit(
            row.max_daily_upload_bytes,
            config.max_daily_upload_bytes,
        ),
        uploaded_today_bytes: row.uploaded_bytes.unsigned_abs(),
    })
}

/// Does nothing if this host doesn't know the user.
pub async fn update_user_limits(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
    update: &UserAssetLimitsUpdate,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        INSERT INTO user_asset_limits AS l (
            user_name, user_host, max_asset_bytes, max_daily_upload_bytes
        )
        SELECT name, host, $3, $4 FROM users WHERE name = $1 AND host = $2
        ON CONFLICT (user_name, user_host) DO UPDATE SET
            max_asset_bytes = CASE WHEN $5
                THEN EXCLUDED.max_asset_bytes ELSE l.max_asset_bytes END,
            max_daily_upload_bytes = CASE WHEN $6
                THEN EXCLUDED.max_daily_upload_bytes ELSE l.max_daily_upload_bytes END
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        limit_column(update.file_size.flatten())?,
        limit_column(update.daily_upload.flatten())?,
        update.file_size.is_some(),
        update.daily_upload.is_some(),
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// The limits of the asset store that a text channel's messages use. Fails
/// with `NotFound` if the text channel is gone.
pub async fn get_store_limits(
    executor: impl PgExecutor<'_>,
    text_channel_id: TextChannelId,
) -> ApiResult<AssetStoreLimits> {
    let row = sqlx::query!(
        r#"
        SELECT s.max_total_bytes, (
            SELECT COALESCE(SUM(GREATEST(size, $2)), 0)::BIGINT
            FROM assets WHERE asset_store_id = s.id
        ) AS "used_bytes!"
        FROM asset_stores s WHERE s.id = text_channel_asset_store_id($1)
        "#,
        text_channel_id.as_uuid(),
        MIN_COUNTED_BYTES as i64,
    )
    .fetch_one(executor)
    .await?;
    Ok(AssetStoreLimits {
        total_size: row.max_total_bytes.map(i64::unsigned_abs),
        used_bytes: row.used_bytes.unsigned_abs(),
    })
}

/// Does nothing if the text channel is gone.
pub async fn update_store_limit(
    executor: impl PgExecutor<'_>,
    text_channel_id: TextChannelId,
    total_size: Option<u64>,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        UPDATE asset_stores SET max_total_bytes = $2
        WHERE id = text_channel_asset_store_id($1)
        "#,
        text_channel_id.as_uuid(),
        limit_column(total_size)?,
    )
    .execute(executor)
    .await?;
    Ok(())
}

fn limit_column(limit: Option<u64>) -> ApiResult<Option<i64>> {
    limit.map(size_column).transpose()
}

fn size_column(size: u64) -> ApiResult<i64> {
    if size > MAX_SIZE {
        return Err(ApiError::BadRequest(format!(
            "Sizes can be at most {MAX_SIZE} bytes"
        )));
    }
    Ok(size as i64)
}

/// Get the most that a text channel's asset store can hold. Waits for others
/// that add assets to it, until their transactions end, and keeps more from
/// doing so until this one does.
pub async fn lock_store_limit(
    executor: impl PgExecutor<'_>,
    text_channel_id: TextChannelId,
) -> ApiResult<Option<u64>> {
    let limit = sqlx::query_scalar!(
        r#"
        SELECT max_total_bytes FROM asset_stores
        WHERE id = text_channel_asset_store_id($1)
        FOR NO KEY UPDATE
        "#,
        text_channel_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    Ok(limit.map(i64::unsigned_abs))
}

/// Count bytes towards what a user uploaded today, waiting for others that do so
/// until their transactions end.
pub async fn count_upload(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
    bytes: u64,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        INSERT INTO user_asset_limits AS l (
            user_name, user_host, uploaded_bytes
        )
        VALUES ($1, $2, $3)
        ON CONFLICT (user_name, user_host) DO UPDATE SET
            uploaded_bytes = EXCLUDED.uploaded_bytes + CASE
                WHEN l.uploaded_on = EXCLUDED.uploaded_on
                THEN l.uploaded_bytes ELSE 0 END,
            uploaded_on = EXCLUDED.uploaded_on
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        size_column(bytes)?,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Insert an asset that is yet to be uploaded in the asset store that a text
/// channel's messages use. Fails with `NotFound` if the text channel is gone.
pub async fn insert(
    executor: impl PgExecutor<'_>,
    text_channel_id: TextChannelId,
    uploader: &UserRef,
    new_asset: &NewAsset,
) -> ApiResult<Asset> {
    let id = sqlx::query_scalar!(
        r#"
        INSERT INTO assets (
            asset_store_id, uploader_name, uploader_host, name, content_type,
            size
        )
        SELECT store_id, $2, $3, $4, $5, $6
        FROM text_channel_asset_store_id($1) store_id
        WHERE store_id IS NOT NULL
        RETURNING id AS "id: AssetId"
        "#,
        text_channel_id.as_uuid(),
        uploader.name,
        uploader.host.as_str(),
        new_asset.name,
        new_asset.content_type,
        size_column(new_asset.size)?,
    )
    .fetch_one(executor)
    .await?;
    Ok(Asset {
        id,
        name: new_asset.name.clone(),
        content_type: new_asset.content_type.clone(),
        size: new_asset.size,
    })
}

pub async fn get_by_id(
    executor: impl PgExecutor<'_>,
    asset_id: AssetId,
) -> ApiResult<StoredAsset> {
    let row = sqlx::query!(
        r#"
        SELECT name, content_type, size, uploader_name,
            uploader_host AS "uploader_host: Host",
            completed_at IS NOT NULL AS "is_complete!"
        FROM assets WHERE id = $1
        "#,
        asset_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    Ok(StoredAsset {
        asset: Asset {
            id: asset_id,
            name: row.name,
            content_type: row.content_type,
            // The column only has sizes from 0
            size: row.size.unsigned_abs(),
        },
        uploader: row
            .uploader_name
            .zip(row.uploader_host)
            .map(|(name, host)| UserRef::new(name, host)),
        is_complete: row.is_complete,
    })
}

/// Keep an asset from being completed or deleted until the transaction ends,
/// and return whether it already is complete.
pub async fn lock_and_check_complete(
    executor: impl PgExecutor<'_>,
    asset_id: AssetId,
) -> ApiResult<bool> {
    Ok(sqlx::query_scalar!(
        r#"
        SELECT completed_at IS NOT NULL AS "is_complete!"
        FROM assets WHERE id = $1 FOR UPDATE
        "#,
        asset_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?)
}

/// Fails with `NotFound` if the asset was deleted.
pub async fn complete(
    executor: impl PgExecutor<'_>,
    asset_id: AssetId,
) -> ApiResult<()> {
    let result = sqlx::query!(
        "UPDATE assets SET completed_at = NOW() WHERE id = $1",
        asset_id.as_uuid(),
    )
    .execute(executor)
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(())
}

/// The given assets that can be downloaded, with the server or DM channel that
/// owns the channel of each.
pub async fn get_owners_of_complete(
    pool: &DbPool,
    asset_ids: &[AssetId],
) -> ApiResult<Vec<(AssetId, TextChannelOwner)>> {
    let rows = sqlx::query!(
        r#"
        SELECT a.id AS "id: AssetId", c.server_id AS "server_id?",
            s.dm_channel_id
        FROM assets a
        JOIN asset_stores s ON s.id = a.asset_store_id
        LEFT JOIN server_channels c ON c.id = s.server_channel_id
        WHERE a.id = ANY($1) AND a.completed_at IS NOT NULL
        "#,
        &uuids(asset_ids),
    )
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            super::channels::owner(row.server_id, row.dm_channel_id)
                .map(|owner| (row.id, owner))
        })
        .collect()
}

/// Delete an asset, unless it is attached to a message. Returns whether it was
/// deleted.
pub async fn delete_unattached(
    executor: impl PgExecutor<'_>,
    asset_id: AssetId,
) -> ApiResult<bool> {
    let result = sqlx::query!(
        "DELETE FROM assets WHERE id = $1 AND message_id IS NULL",
        asset_id.as_uuid(),
    )
    .execute(executor)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Attach assets to a message, whose change has to be rolled back if this
/// fails. They must be in the asset store of the message's channel. Those not
/// attached before must be the author's, and are deleted with the message.
pub async fn attach(
    conn: &mut PgConnection,
    text_channel_id: TextChannelId,
    message_id: MessageId,
    author: &UserRef,
    asset_ids: &[AssetId],
) -> ApiResult<()> {
    let result = sqlx::query!(
        r#"
        UPDATE assets SET message_id = COALESCE(message_id, $1)
        WHERE id = ANY($2) AND completed_at IS NOT NULL
            AND asset_store_id = text_channel_asset_store_id($3)
            AND (message_id IS NOT NULL
                OR uploader_name = $4 AND uploader_host = $5)
        "#,
        message_id.as_uuid(),
        &uuids(asset_ids),
        text_channel_id.as_uuid(),
        author.name,
        author.host.as_str(),
    )
    .execute(conn)
    .await?;
    // Also fewer if one is repeated
    if result.rows_affected() != asset_ids.len() as u64 {
        return Err(ApiError::BadRequest(
            "Attachments must be different files that were uploaded to this \
             channel and still exist"
                .into(),
        ));
    }
    Ok(())
}

/// Delete the assets that were uploaded with a message, except for those to
/// `keep`.
pub async fn delete_by_message(
    executor: impl PgExecutor<'_>,
    message_id: MessageId,
    keep: &[AssetId],
) -> ApiResult<()> {
    sqlx::query!(
        "DELETE FROM assets WHERE message_id = $1 AND id <> ALL($2)",
        message_id.as_uuid(),
        &uuids(keep),
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Delete the assets that were uploaded before a time and aren't attached to a
/// message, along with uploads that started before it and didn't finish.
pub async fn delete_all_unattached(
    executor: impl PgExecutor<'_>,
    uploaded_before: OffsetDateTime,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        DELETE FROM assets
        WHERE message_id IS NULL AND COALESCE(completed_at, created_at) < $1
        "#,
        uploaded_before,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Assets whose files are left to delete.
pub async fn get_deleted_files(
    executor: impl PgExecutor<'_>,
) -> ApiResult<Vec<AssetId>> {
    Ok(sqlx::query_scalar!(
        r#"SELECT asset_id AS "asset_id: AssetId" FROM deleted_asset_files"#,
    )
    .fetch_all(executor)
    .await?)
}

pub async fn forget_deleted_files(
    executor: impl PgExecutor<'_>,
    asset_ids: &[AssetId],
) -> ApiResult<()> {
    sqlx::query!(
        "DELETE FROM deleted_asset_files WHERE asset_id = ANY($1)",
        &uuids(asset_ids),
    )
    .execute(executor)
    .await?;
    Ok(())
}

fn uuids(asset_ids: &[AssetId]) -> Vec<Uuid> {
    asset_ids.iter().map(AssetId::as_uuid).collect()
}
