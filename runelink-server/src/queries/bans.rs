use runelink_types::{
    ban::{ServerBan, ServerBanTarget},
    host::Host,
    server::ServerId,
    user::UserRef,
};
use sqlx::PgExecutor;

use crate::error::{ApiError, ApiResult};

/// Ban a user or host, failing if they already are.
pub async fn insert(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    target: ServerBanTarget,
    creator: UserRef,
) -> ApiResult<ServerBan> {
    let created_at = sqlx::query_scalar!(
        r#"
        INSERT INTO server_bans (
            server_id, host, user_name, creator_name, creator_host
        )
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT DO NOTHING
        RETURNING created_at
        "#,
        server_id.as_uuid(),
        target.host.as_str(),
        target.user_name,
        creator.name,
        creator.host.as_str(),
    )
    .fetch_optional(executor)
    .await?
    .ok_or_else(|| ApiError::Conflict("Already banned".into()))?;
    Ok(ServerBan {
        target,
        creator,
        created_at,
    })
}

pub async fn get_by_server(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
) -> ApiResult<Vec<ServerBan>> {
    let rows = sqlx::query!(
        r#"
        SELECT host AS "host: Host", user_name, creator_name,
            creator_host AS "creator_host: Host", created_at
        FROM server_bans
        WHERE server_id = $1
        ORDER BY created_at DESC
        "#,
        server_id.as_uuid(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| ServerBan {
            target: ServerBanTarget {
                host: row.host,
                user_name: row.user_name,
            },
            creator: UserRef::new(row.creator_name, row.creator_host),
            created_at: row.created_at,
        })
        .collect())
}

pub async fn delete(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    target: &ServerBanTarget,
) -> ApiResult<()> {
    let result = sqlx::query!(
        r#"
        DELETE FROM server_bans
        WHERE server_id = $1 AND host = $2
            AND user_name IS NOT DISTINCT FROM $3
        "#,
        server_id.as_uuid(),
        target.host.as_str(),
        target.user_name,
    )
    .execute(executor)
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(())
}
