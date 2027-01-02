use runelink_types::{
    host::Host,
    invite::{ServerInvite, ServerInviteUse},
    server::ServerId,
    user::UserRef,
};
use sqlx::{PgExecutor, types::Json};
use time::OffsetDateTime;

use crate::{
    auth_service::NAME_REUSE_DELAY,
    db,
    error::{ApiError, ApiResult},
};

/// Store a new invite, whose uses are ignored.
pub async fn insert(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    invite: &ServerInvite,
) -> ApiResult<()> {
    let max_uses = invite
        .max_uses
        .map(i32::try_from)
        .transpose()
        .map_err(|_| ApiError::BadRequest("Too many uses".into()))?;
    sqlx::query!(
        r#"
        INSERT INTO server_invites (
            server_id, code, user_name, user_host, max_uses, creator_name,
            creator_host, created_at, expires_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9)
        "#,
        server_id.as_uuid(),
        invite.code,
        invite.user_ref.as_ref().map(|user_ref| &user_ref.name),
        invite
            .user_ref
            .as_ref()
            .map(|user_ref| user_ref.host.as_str()),
        max_uses,
        invite.creator.name,
        invite.creator.host.as_str(),
        invite.created_at,
        invite.expires_at,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// A server's invites, newest first: all of them, or only the one with a code
/// or those for a user.
pub async fn get(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    code: Option<&str>,
    user_ref: Option<&UserRef>,
) -> ApiResult<Vec<ServerInvite>> {
    // PostgreSQL would refuse it rather than find nothing, which would tell
    // that the server exists.
    if code.is_some_and(|code| code.contains('\0')) {
        return Ok(Vec::new());
    }
    let rows = sqlx::query!(
        r#"
        SELECT
            i.code,
            i.user_name,
            i.user_host AS "user_host: Host",
            i.max_uses,
            i.creator_name,
            i.creator_host AS "creator_host: Host",
            i.created_at,
            i.expires_at,
            i.revoked_at,
            COALESCE(
                (
                    SELECT jsonb_agg(
                        jsonb_build_object(
                            'user_ref', jsonb_build_object(
                                'name', u.user_name, 'host', u.user_host
                            ),
                            'used_at', u.used_at
                        )
                        ORDER BY u.used_at
                    )
                    FROM server_invite_uses u
                    WHERE u.invite_code = i.code
                ),
                '[]'
            ) AS "uses!: Json<Vec<ServerInviteUse>>"
        FROM server_invites i
        WHERE i.server_id = $1
            AND ($2::TEXT IS NULL OR i.code = $2)
            AND (
                $3::TEXT IS NULL
                OR (i.user_name = $3 AND i.user_host = $4)
            )
        ORDER BY i.created_at DESC
        "#,
        server_id.as_uuid(),
        code,
        user_ref.map(|user_ref| &user_ref.name),
        user_ref.map(|user_ref| user_ref.host.as_str()),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| ServerInvite {
            code: row.code,
            user_ref: row
                .user_name
                .zip(row.user_host)
                .map(|(name, host)| UserRef::new(name, host)),
            max_uses: row.max_uses.map(i32::unsigned_abs),
            creator: UserRef::new(row.creator_name, row.creator_host),
            created_at: row.created_at,
            expires_at: row.expires_at,
            revoked_at: row.revoked_at,
            uses: row.uses.0,
        })
        .collect())
}

/// Whether an invite isn't for someone who had the user's name before them,
/// given when their home host says their account was created. A name can only be
/// taken again after [`NAME_REUSE_DELAY`], so half of that is left for the
/// hosts' clocks to differ in either direction.
pub fn is_for_account(
    invite: &ServerInvite,
    account_created_at: OffsetDateTime,
) -> bool {
    invite.user_ref.is_none()
        || invite.created_at >= account_created_at - NAME_REUSE_DELAY / 2
}

/// The newest invite that lets a user join: the one with the code, or without a
/// code, one that is for them. It must also pass [`is_for_account`], and if it
/// doesn't, no older one would.
pub async fn find_admitting(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    code: Option<&str>,
    user_ref: &UserRef,
) -> ApiResult<Option<ServerInvite>> {
    let invitee = code.is_none().then_some(user_ref);
    let invites = get(executor, server_id, code, invitee).await?;
    Ok(invites
        .into_iter()
        .find(|invite| invite.admits(user_ref, db::now())))
}

pub async fn update_expiry(
    executor: impl PgExecutor<'_>,
    code: &str,
    expires_at: Option<OffsetDateTime>,
) -> ApiResult<()> {
    sqlx::query!(
        "UPDATE server_invites SET expires_at = $2 WHERE code = $1",
        code,
        expires_at,
    )
    .execute(executor)
    .await?;
    Ok(())
}

pub async fn revoke(
    executor: impl PgExecutor<'_>,
    code: &str,
    revoked_at: OffsetDateTime,
) -> ApiResult<()> {
    sqlx::query!(
        "UPDATE server_invites SET revoked_at = $2 WHERE code = $1",
        code,
        revoked_at,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Revoke the unused invites for a user, so that once removed from the server
/// they need a new one to come back.
pub async fn revoke_unused_for(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    user_ref: &UserRef,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        UPDATE server_invites i
        SET revoked_at = $4
        WHERE i.server_id = $1
            AND i.user_name = $2
            AND i.user_host = $3
            AND i.revoked_at IS NULL
            AND NOT EXISTS (
                SELECT 1
                FROM server_invite_uses u
                WHERE u.invite_code = i.code
            )
        "#,
        server_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
        db::now(),
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Delete the unused invites for a deleted user, to every server on this host.
/// Used ones stay, as the record of how they joined.
pub async fn delete_unused_for(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        DELETE FROM server_invites i
        WHERE i.user_name = $1
            AND i.user_host = $2
            AND NOT EXISTS (
                SELECT 1
                FROM server_invite_uses u
                WHERE u.invite_code = i.code
            )
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .execute(executor)
    .await?;
    Ok(())
}

pub async fn insert_use(
    executor: impl PgExecutor<'_>,
    code: &str,
    user_ref: &UserRef,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        INSERT INTO server_invite_uses (invite_code, user_name, user_host)
        VALUES ($1, $2, $3)
        "#,
        code,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .execute(executor)
    .await?;
    Ok(())
}
