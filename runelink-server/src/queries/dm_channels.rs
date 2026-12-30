use std::collections::{HashMap, HashSet};

use runelink_types::{
    channel::TextChannelId,
    dm_channel::{
        DmChannel, DmChannelContent, DmChannelId, DmChannelKind,
        DmChannelMember, DmChannelMembership, DmChannelRef, DmChannelRole,
        DmChannelUpdate, FullDmChannelMembership,
    },
    host::Host,
    user::{User, UserRef},
};
use sqlx::{PgConnection, PgExecutor, types::Json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    config::HostConfig,
    db::DbPool,
    error::{ApiError, ApiResult},
};

struct DmChannelRow {
    id: DmChannelId,
    kind: DmChannelKind,
    title: Option<String>,
    user_refs: Option<Json<[UserRef; 2]>>,
    text_channel_id: TextChannelId,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

impl DmChannelRow {
    fn into_dm_channel(self, host: Host) -> ApiResult<DmChannel> {
        let content = match self.kind {
            DmChannelKind::OneToOne => DmChannelContent::OneToOne {
                user_refs: self
                    .user_refs
                    .ok_or_else(|| {
                        ApiError::Internal(
                            "One-to-one user_refs is null".into(),
                        )
                    })?
                    .0,
            },
            DmChannelKind::Group => {
                DmChannelContent::Group { title: self.title }
            }
        };
        Ok(DmChannel {
            id: self.id,
            host,
            content,
            text_channel_id: self.text_channel_id,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

/// A one-to-one DM channel's users, as stored.
fn user_refs_value(
    dm_channel: &DmChannel,
) -> ApiResult<Option<serde_json::Value>> {
    match &dm_channel.content {
        DmChannelContent::OneToOne { user_refs } => {
            serde_json::to_value(user_refs)
                .map(Some)
                .map_err(|error| ApiError::Internal(error.to_string()))
        }
        DmChannelContent::Group { .. } => Ok(None),
    }
}

struct MemberRow {
    user: Option<Json<User>>,
    role: DmChannelRole,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

impl TryFrom<MemberRow> for DmChannelMember {
    type Error = ApiError;

    fn try_from(row: MemberRow) -> ApiResult<Self> {
        let user = row.user.ok_or(ApiError::Internal("User is null".into()))?;
        Ok(DmChannelMember {
            user: user.0,
            role: row.role,
            joined_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

/// Insert a local DM channel, with the times it carries, along with its text
/// channel and asset store.
pub async fn insert(
    conn: &mut PgConnection,
    dm_channel: &DmChannel,
) -> ApiResult<()> {
    sqlx::query!(
        "INSERT INTO text_channels (id) VALUES ($1)",
        dm_channel.text_channel_id.as_uuid(),
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        r#"
        INSERT INTO dm_channels (
            id, kind, title, user_refs, text_channel_id, created_at,
            updated_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7)
        "#,
        dm_channel.id.as_uuid(),
        dm_channel.kind() as DmChannelKind,
        dm_channel.title(),
        user_refs_value(dm_channel)?,
        dm_channel.text_channel_id.as_uuid(),
        dm_channel.created_at,
        dm_channel.updated_at,
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        "INSERT INTO asset_stores (dm_channel_id) VALUES ($1)",
        dm_channel.id.as_uuid(),
    )
    .execute(&mut *conn)
    .await?;
    Ok(())
}

pub async fn get_by_id(
    executor: impl PgExecutor<'_>,
    host: &Host,
    dm_channel_id: DmChannelId,
) -> ApiResult<DmChannel> {
    let row = sqlx::query_as!(
        DmChannelRow,
        r#"
        SELECT id, kind AS "kind: DmChannelKind", title,
            user_refs AS "user_refs: Json<[UserRef; 2]>", text_channel_id,
            created_at, updated_at
        FROM dm_channels
        WHERE id = $1
        "#,
        dm_channel_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    row.into_dm_channel(host.clone())
}

/// Delete a local DM channel, along with its text channel and messages.
pub async fn delete(
    executor: impl PgExecutor<'_>,
    dm_channel_id: DmChannelId,
) -> ApiResult<()> {
    let result = sqlx::query!(
        "DELETE FROM dm_channels WHERE id = $1",
        dm_channel_id.as_uuid(),
    )
    .execute(executor)
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(())
}

/// A group's title, trimmed. Titles may be left out, but not empty.
pub fn normalize_title(title: Option<&str>) -> ApiResult<Option<String>> {
    let title = title.map(str::trim);
    super::check_text(title, None)?;
    Ok(title.map(String::from))
}

/// Change a group's title.
pub async fn update(
    conn: &mut PgConnection,
    host: &Host,
    dm_channel_id: DmChannelId,
    update: &DmChannelUpdate,
) -> ApiResult<DmChannel> {
    let dm_channel = get_by_id(&mut *conn, host, dm_channel_id).await?;
    let DmChannelContent::Group { title } = &dm_channel.content else {
        return Err(ApiError::BadRequest(
            "Only group DM channels have titles".into(),
        ));
    };
    if dm_channel.updated_at != update.expected_updated_at {
        return Err(ApiError::Conflict(
            "Resource changed. Reload it before saving.".into(),
        ));
    }
    let new_title = match &update.title {
        None => return Ok(dm_channel),
        Some(None) => None,
        Some(Some(new_title)) => normalize_title(Some(new_title))?,
    };
    if new_title.as_deref() == title.as_deref() {
        return Ok(dm_channel);
    }
    let row = sqlx::query_as!(
        DmChannelRow,
        r#"
        UPDATE dm_channels SET title = $2
        WHERE id = $1
        RETURNING id, kind AS "kind: DmChannelKind", title,
            user_refs AS "user_refs: Json<[UserRef; 2]>", text_channel_id,
            created_at, updated_at
        "#,
        dm_channel_id.as_uuid(),
        new_title,
    )
    .fetch_one(&mut *conn)
    .await?;
    row.into_dm_channel(host.clone())
}

/// Add a member to a local DM channel.
pub async fn insert_member(
    executor: impl PgExecutor<'_>,
    dm_channel_id: DmChannelId,
    user_ref: &UserRef,
    role: DmChannelRole,
    joined_at: OffsetDateTime,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        INSERT INTO dm_channel_members (
            dm_channel_id, user_name, user_host, role, created_at, updated_at
        )
        VALUES ($1, $2, $3, $4, $5, $5)
        "#,
        dm_channel_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
        role as DmChannelRole,
        joined_at,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Change the role of a member of a local DM channel.
pub async fn update_member(
    executor: impl PgExecutor<'_>,
    dm_channel_id: DmChannelId,
    user_ref: &UserRef,
    role: DmChannelRole,
) -> ApiResult<()> {
    let result = sqlx::query!(
        r#"
        UPDATE dm_channel_members SET role = $4
        WHERE dm_channel_id = $1 AND user_name = $2 AND user_host = $3
        "#,
        dm_channel_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
        role as DmChannelRole,
    )
    .execute(executor)
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(())
}

pub async fn get_member(
    executor: impl PgExecutor<'_>,
    dm_channel_id: DmChannelId,
    user_ref: &UserRef,
) -> ApiResult<DmChannelMember> {
    sqlx::query_as!(
        MemberRow,
        r#"
        SELECT
            to_jsonb(u) - 'bio' AS "user: Json<User>",
            m.role AS "role: DmChannelRole",
            m.created_at,
            m.updated_at
        FROM dm_channel_members m
        JOIN users u ON u.name = m.user_name AND u.host = m.user_host
        WHERE m.dm_channel_id = $1 AND m.user_name = $2 AND m.user_host = $3
        "#,
        dm_channel_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_one(executor)
    .await?
    .try_into()
}

/// A membership in a local DM channel, with the user.
pub async fn get_full_membership(
    conn: &mut PgConnection,
    config: &HostConfig,
    dm_channel_id: DmChannelId,
    user_ref: &UserRef,
) -> ApiResult<FullDmChannelMembership> {
    let member = get_member(&mut *conn, dm_channel_id, user_ref).await?;
    let dm_channel =
        get_by_id(conn, config.public_host(), dm_channel_id).await?;
    Ok(FullDmChannelMembership {
        dm_channel,
        user: member.user,
        role: member.role,
        joined_at: member.joined_at,
        updated_at: member.updated_at,
        synced_at: None,
    })
}

pub async fn get_members(
    executor: impl PgExecutor<'_>,
    dm_channel_id: DmChannelId,
) -> ApiResult<Vec<DmChannelMember>> {
    sqlx::query_as!(
        MemberRow,
        r#"
        SELECT
            to_jsonb(u) - 'bio' AS "user: Json<User>",
            m.role AS "role: DmChannelRole",
            m.created_at,
            m.updated_at
        FROM dm_channel_members m
        JOIN users u ON u.name = m.user_name AND u.host = m.user_host
        WHERE m.dm_channel_id = $1
        ORDER BY u.name, u.host
        "#,
        dm_channel_id.as_uuid(),
    )
    .fetch_all(executor)
    .await?
    .into_iter()
    .map(DmChannelMember::try_from)
    .collect()
}

/// The members of a local DM channel and their roles.
pub async fn get_roles(
    executor: impl PgExecutor<'_>,
    dm_channel_id: DmChannelId,
) -> ApiResult<Vec<(UserRef, DmChannelRole)>> {
    let rows = sqlx::query!(
        r#"
        SELECT user_name, user_host AS "user_host: Host",
            role AS "role: DmChannelRole"
        FROM dm_channel_members
        WHERE dm_channel_id = $1
        "#,
        dm_channel_id.as_uuid(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (UserRef::new(row.user_name, row.user_host), row.role))
        .collect())
}

/// A user's role in a local DM channel, if they are a member.
pub async fn find_role(
    executor: impl PgExecutor<'_>,
    dm_channel_id: DmChannelId,
    user_ref: &UserRef,
) -> ApiResult<Option<DmChannelRole>> {
    let role = sqlx::query_scalar!(
        r#"
        SELECT role AS "role: DmChannelRole" FROM dm_channel_members
        WHERE dm_channel_id = $1 AND user_name = $2 AND user_host = $3
        "#,
        dm_channel_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_optional(executor)
    .await?;
    Ok(role)
}

/// The member who joined a local DM channel first.
pub async fn get_longest_standing_member(
    executor: impl PgExecutor<'_>,
    dm_channel_id: DmChannelId,
) -> ApiResult<Option<UserRef>> {
    let row = sqlx::query!(
        r#"
        SELECT user_name, user_host AS "user_host: Host"
        FROM dm_channel_members
        WHERE dm_channel_id = $1
        ORDER BY created_at, user_name, user_host
        LIMIT 1
        "#,
        dm_channel_id.as_uuid(),
    )
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|row| UserRef::new(row.user_name, row.user_host)))
}

pub async fn delete_member(
    executor: impl PgExecutor<'_>,
    dm_channel_id: DmChannelId,
    user_ref: &UserRef,
) -> ApiResult<()> {
    let result = sqlx::query!(
        r#"
        DELETE FROM dm_channel_members
        WHERE dm_channel_id = $1 AND user_name = $2 AND user_host = $3
        "#,
        dm_channel_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
    )
    .execute(executor)
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(())
}

/// The local DM channels a user is in.
pub async fn get_local_ids_for_user(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
) -> ApiResult<Vec<DmChannelId>> {
    let ids = sqlx::query_scalar!(
        r#"
        SELECT dm_channel_id FROM dm_channel_members
        WHERE user_name = $1 AND user_host = $2
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(ids.into_iter().map(Into::into).collect())
}

/// The DM channels a local user is in, on this host and announced by others,
/// latest message first. Those without one go by when they were created.
pub async fn get_by_user(
    pool: &DbPool,
    host: &Host,
    user_ref: &UserRef,
) -> ApiResult<Vec<DmChannelMembership>> {
    let rows = sqlx::query!(
        r#"
        -- Local DM channels
        SELECT
            $3 AS "host!: Host", d.id AS "id!", d.kind AS "kind!: DmChannelKind",
            d.title, d.user_refs AS "user_refs: Json<[UserRef; 2]>",
            d.text_channel_id AS "text_channel_id!",
            d.created_at AS "created_at!", d.updated_at AS "updated_at!",
            m.role AS "role!: DmChannelRole",
            m.created_at AS "joined_at!",
            m.updated_at AS "member_updated_at!",
            NULL::TIMESTAMPTZ AS synced_at,
            COALESCE(latest.created_at, d.created_at) AS "latest_at!"
        FROM dm_channels d
        JOIN dm_channel_members m ON m.dm_channel_id = d.id
        LEFT JOIN LATERAL (
            SELECT created_at
            FROM messages
            WHERE text_channel_id = d.text_channel_id
            ORDER BY created_at DESC, id DESC
            LIMIT 1
        ) latest ON TRUE
        WHERE m.user_name = $1 AND m.user_host = $2

        UNION ALL

        -- Cached remote DM channels
        SELECT
            d.host, d.id, d.kind, d.title, d.user_refs, d.text_channel_id,
            d.remote_created_at, d.remote_updated_at,
            m.role, m.remote_created_at, m.remote_updated_at, m.synced_at,
            COALESCE(d.latest_message_created_at, d.remote_created_at)
        FROM cached_remote_dm_channels d
        JOIN user_remote_dm_channel_memberships m
            ON m.remote_dm_channel_host = d.host
                AND m.remote_dm_channel_id = d.id
        WHERE m.user_name = $1 AND m.user_host = $2 AND m.announced

        ORDER BY 13 DESC, 1, 2 -- latest_at, then host and ID
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        host.as_str(),
    )
    .fetch_all(pool)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(DmChannelMembership {
                dm_channel: DmChannelRow {
                    id: row.id.into(),
                    kind: row.kind,
                    title: row.title,
                    user_refs: row.user_refs,
                    text_channel_id: row.text_channel_id.into(),
                    created_at: row.created_at,
                    updated_at: row.updated_at,
                }
                .into_dm_channel(row.host)?,
                user_ref: user_ref.clone(),
                role: row.role,
                joined_at: row.joined_at,
                updated_at: row.member_updated_at,
                synced_at: row.synced_at,
            })
        })
        .collect()
}

/// Cache a remote DM channel, unless a newer version is cached.
pub async fn upsert_remote(
    executor: impl PgExecutor<'_>,
    dm_channel: &DmChannel,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        INSERT INTO cached_remote_dm_channels (
            host, id, kind, title, user_refs, text_channel_id,
            remote_created_at, remote_updated_at, synced_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW())
        ON CONFLICT (host, id) DO UPDATE
            SET title = EXCLUDED.title,
                remote_updated_at = EXCLUDED.remote_updated_at,
                synced_at = NOW()
        WHERE cached_remote_dm_channels.remote_updated_at
            <= EXCLUDED.remote_updated_at
        "#,
        dm_channel.host.as_str(),
        dm_channel.id.as_uuid(),
        dm_channel.kind() as DmChannelKind,
        dm_channel.title(),
        user_refs_value(dm_channel)?,
        dm_channel.text_channel_id.as_uuid(),
        dm_channel.created_at,
        dm_channel.updated_at,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Update a cached remote DM channel, unless a newer version is cached. DM
/// channels that are not cached stay that way. Returns whether it was updated.
pub async fn update_remote(
    pool: &DbPool,
    dm_channel: &DmChannel,
) -> ApiResult<bool> {
    let result = sqlx::query!(
        r#"
        UPDATE cached_remote_dm_channels
        SET title = $3, remote_updated_at = $4, synced_at = NOW()
        WHERE host = $1 AND id = $2 AND remote_updated_at <= $4
        "#,
        dm_channel.host.as_str(),
        dm_channel.id.as_uuid(),
        dm_channel.title(),
        dm_channel.updated_at,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// Forget a remote DM channel, along with the memberships cached for it.
pub async fn delete_remote(
    pool: &DbPool,
    dm_channel_ref: &DmChannelRef,
) -> ApiResult<()> {
    sqlx::query!(
        "DELETE FROM cached_remote_dm_channels WHERE host = $1 AND id = $2",
        dm_channel_ref.host.as_str(),
        dm_channel_ref.id.as_uuid(),
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Cache a local user's membership of a remote DM channel, whose DM channel
/// must be cached, unless a newer version is cached. A cached membership stays
/// announced once it is. Returns whether the membership is newly announced,
/// whether or not it was cached before.
pub async fn upsert_remote_membership(
    executor: impl PgExecutor<'_>,
    membership: &DmChannelMembership,
    announced: bool,
) -> ApiResult<bool> {
    let newly_announced = sqlx::query_scalar!(
        r#"
        WITH previous AS (
            SELECT announced FROM user_remote_dm_channel_memberships
            WHERE user_name = $1 AND user_host = $2
                AND remote_dm_channel_host = $3 AND remote_dm_channel_id = $4
        )
        INSERT INTO user_remote_dm_channel_memberships (
            user_name, user_host, remote_dm_channel_host, remote_dm_channel_id,
            role, announced, remote_created_at, remote_updated_at, synced_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW())
        ON CONFLICT (
            user_name, user_host, remote_dm_channel_host, remote_dm_channel_id
        ) DO UPDATE
            SET role = EXCLUDED.role,
                announced = user_remote_dm_channel_memberships.announced
                    OR EXCLUDED.announced,
                remote_created_at = EXCLUDED.remote_created_at,
                remote_updated_at = EXCLUDED.remote_updated_at,
                synced_at = NOW()
        WHERE user_remote_dm_channel_memberships.remote_updated_at
            <= EXCLUDED.remote_updated_at
        RETURNING announced
            AND NOT COALESCE((SELECT announced FROM previous), FALSE)
            AS "newly_announced!"
        "#,
        membership.user_ref.name,
        membership.user_ref.host.as_str(),
        membership.dm_channel.host.as_str(),
        membership.dm_channel.id.as_uuid(),
        membership.role as DmChannelRole,
        announced,
        membership.joined_at,
        membership.updated_at,
    )
    .fetch_optional(executor)
    .await?;
    Ok(newly_announced.unwrap_or(false))
}

/// Announce the local users' cached memberships of a remote DM channel that
/// it was created with, which joined when it was created. Members added later
/// are announced only by their own membership updates, so that an update to
/// the DM channel never announces an add that may yet fail. Returns the users
/// whose memberships were not announced before.
pub async fn announce_remote_founders(
    pool: &DbPool,
    dm_channel_ref: &DmChannelRef,
) -> ApiResult<Vec<UserRef>> {
    let rows = sqlx::query!(
        r#"
        UPDATE user_remote_dm_channel_memberships m SET announced = TRUE
        FROM cached_remote_dm_channels d
        WHERE m.remote_dm_channel_host = $1 AND m.remote_dm_channel_id = $2
            AND d.host = m.remote_dm_channel_host
            AND d.id = m.remote_dm_channel_id
            AND m.remote_created_at = d.remote_created_at
            AND NOT m.announced
        RETURNING m.user_name, m.user_host AS "user_host: Host"
        "#,
        dm_channel_ref.host.as_str(),
        dm_channel_ref.id.as_uuid(),
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| UserRef::new(row.user_name, row.user_host))
        .collect())
}

/// Forget a local user's membership of a remote DM channel, if it is cached,
/// returning whether it was announced.
pub async fn delete_remote_membership(
    pool: &DbPool,
    dm_channel_ref: &DmChannelRef,
    user_ref: &UserRef,
) -> ApiResult<Option<bool>> {
    let announced = sqlx::query_scalar!(
        r#"
        DELETE FROM user_remote_dm_channel_memberships
        WHERE remote_dm_channel_host = $1 AND remote_dm_channel_id = $2
            AND user_name = $3 AND user_host = $4
        RETURNING announced
        "#,
        dm_channel_ref.host.as_str(),
        dm_channel_ref.id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_optional(pool)
    .await?;
    Ok(announced)
}

/// Move each cached remote DM channel on `host` forward to the latest message
/// time given for its text channel, which may each appear at most once. Text
/// channels of servers are ignored.
pub async fn note_remote_latest_messages(
    executor: impl PgExecutor<'_>,
    host: &Host,
    latest: &[(TextChannelId, OffsetDateTime)],
) -> ApiResult<()> {
    let (text_channel_ids, times): (Vec<Uuid>, Vec<OffsetDateTime>) = latest
        .iter()
        .map(|(text_channel_id, time)| (text_channel_id.as_uuid(), *time))
        .unzip();
    sqlx::query!(
        r#"
        UPDATE cached_remote_dm_channels d
        SET latest_message_created_at = latest.created_at
        FROM UNNEST($2::UUID[], $3::TIMESTAMPTZ[])
            AS latest (text_channel_id, created_at)
        WHERE d.host = $1 AND d.text_channel_id = latest.text_channel_id
            AND (d.latest_message_created_at IS NULL
                OR d.latest_message_created_at < latest.created_at)
        "#,
        host.as_str(),
        &text_channel_ids,
        &times,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// The local users whose memberships of a remote DM channel are announced.
pub async fn get_remote_members(
    pool: &DbPool,
    dm_channel_ref: &DmChannelRef,
) -> ApiResult<Vec<UserRef>> {
    let rows = sqlx::query!(
        r#"
        SELECT user_name, user_host AS "user_host: Host"
        FROM user_remote_dm_channel_memberships
        WHERE remote_dm_channel_host = $1 AND remote_dm_channel_id = $2
            AND announced
        "#,
        dm_channel_ref.host.as_str(),
        dm_channel_ref.id.as_uuid(),
    )
    .fetch_all(pool)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| UserRef::new(row.user_name, row.user_host))
        .collect())
}

/// The names of `host`'s users in each local DM channel they are in.
pub async fn get_local_members_from(
    executor: impl PgExecutor<'_>,
    host: &Host,
) -> ApiResult<HashMap<DmChannelId, HashSet<String>>> {
    let rows = sqlx::query!(
        r#"
        SELECT dm_channel_id, array_agg(user_name) AS "names!"
        FROM dm_channel_members
        WHERE user_host = $1
        GROUP BY dm_channel_id
        "#,
        host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.dm_channel_id.into(), row.names.into_iter().collect()))
        .collect())
}

/// The announced memberships cached in `host`'s DM channels. `host` may not
/// have stored the others yet.
pub async fn get_remote_on(
    executor: impl PgExecutor<'_>,
    host: &Host,
) -> ApiResult<Vec<(DmChannelId, UserRef)>> {
    let rows = sqlx::query!(
        r#"
        SELECT remote_dm_channel_id, user_name, user_host AS "user_host: Host"
        FROM user_remote_dm_channel_memberships
        WHERE remote_dm_channel_host = $1 AND announced
        "#,
        host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let user_ref = UserRef::new(row.user_name, row.user_host);
            (row.remote_dm_channel_id.into(), user_ref)
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Use one connection and roll back every test mutation, as in
    // `queries::messages`.
    async fn test_pool() -> DbPool {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(
                &std::env::var("DATABASE_URL")
                    .expect("Set DATABASE_URL to a migrated test database"),
            )
            .await
            .unwrap();
        sqlx::query("BEGIN").execute(&pool).await.unwrap();
        pool
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn remote_dm_channels_list_by_latest_message() {
        let pool = test_pool().await;
        let local = Host::parse("dm-test.local.example").unwrap();
        let remote = Host::parse("dm-test.remote.example").unwrap();
        let ana = UserRef::new("ana".into(), local.clone());
        sqlx::query("INSERT INTO users (name, host) VALUES ($1, $2)")
            .bind(&ana.name)
            .bind(ana.host.as_str())
            .execute(&pool)
            .await
            .unwrap();
        let now = crate::db::now();
        let [older, newer] = [0, 1].map(|seconds| {
            let created_at = now + time::Duration::seconds(seconds);
            DmChannel {
                id: DmChannelId::new(),
                host: remote.clone(),
                content: DmChannelContent::Group { title: None },
                text_channel_id: TextChannelId::new(),
                created_at,
                updated_at: created_at,
            }
        });
        for dm_channel in [&older, &newer] {
            upsert_remote(&pool, dm_channel).await.unwrap();
            let membership = DmChannelMembership {
                dm_channel: dm_channel.clone(),
                user_ref: ana.clone(),
                role: DmChannelRole::Member,
                joined_at: now,
                updated_at: now,
                synced_at: None,
            };
            upsert_remote_membership(&pool, &membership, true)
                .await
                .unwrap();
        }
        let listed = async || {
            get_by_user(&pool, &local, &ana)
                .await
                .unwrap()
                .into_iter()
                .map(|membership| membership.dm_channel.id)
                .collect::<Vec<_>>()
        };

        // Without messages, the newer DM channel comes first.
        assert_eq!(listed().await, [newer.id, older.id]);

        // A message in the older one moves it ahead, and an earlier one, as
        // from a summary fetched before it, doesn't move it back.
        for seconds in [10, 0] {
            note_remote_latest_messages(
                &pool,
                &remote,
                &[(
                    older.text_channel_id,
                    now + time::Duration::seconds(seconds),
                )],
            )
            .await
            .unwrap();
            assert_eq!(listed().await, [older.id, newer.id]);
        }
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn cached_memberships_count_once_announced() {
        let pool = test_pool().await;
        let local = Host::parse("dm-test.local.example").unwrap();
        let [ana, ben, cat] = ["ana", "ben", "cat"]
            .map(|name| UserRef::new(name.into(), local.clone()));
        for user_ref in [&ana, &ben, &cat] {
            sqlx::query("INSERT INTO users (name, host) VALUES ($1, $2)")
                .bind(&user_ref.name)
                .bind(user_ref.host.as_str())
                .execute(&pool)
                .await
                .unwrap();
        }
        let now = crate::db::now();
        let dm_channel = DmChannel {
            id: DmChannelId::new(),
            host: Host::parse("dm-test.remote.example").unwrap(),
            content: DmChannelContent::Group { title: None },
            text_channel_id: TextChannelId::new(),
            created_at: now,
            updated_at: now,
        };
        let dm_channel_ref = dm_channel.to_ref();
        let membership = |user_ref: &UserRef| DmChannelMembership {
            dm_channel: dm_channel.clone(),
            user_ref: user_ref.clone(),
            role: DmChannelRole::Member,
            joined_at: now,
            updated_at: now,
            synced_at: None,
        };
        upsert_remote(&pool, &dm_channel).await.unwrap();

        // Cached, but neither listed nor sent updates until announced.
        assert!(
            !upsert_remote_membership(&pool, &membership(&ana), false)
                .await
                .unwrap()
        );
        assert!(
            get_remote_members(&pool, &dm_channel_ref)
                .await
                .unwrap()
                .is_empty()
        );
        assert!(get_by_user(&pool, &local, &ana).await.unwrap().is_empty());
        let on_host = get_remote_on(&pool, &dm_channel.host).await.unwrap();
        assert!(on_host.is_empty());
        // Added later, so only its own update announces it, not one about
        // the DM channel.
        let added = DmChannelMembership {
            joined_at: now + time::Duration::seconds(1),
            updated_at: now + time::Duration::seconds(1),
            ..membership(&cat)
        };
        assert!(
            !upsert_remote_membership(&pool, &added, false)
                .await
                .unwrap()
        );

        assert_eq!(
            announce_remote_founders(&pool, &dm_channel_ref)
                .await
                .unwrap(),
            std::slice::from_ref(&ana)
        );
        assert!(
            announce_remote_founders(&pool, &dm_channel_ref)
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            get_remote_members(&pool, &dm_channel_ref).await.unwrap(),
            std::slice::from_ref(&ana)
        );
        assert_eq!(get_by_user(&pool, &local, &ana).await.unwrap().len(), 1);
        assert_eq!(
            get_remote_on(&pool, &dm_channel.host).await.unwrap(),
            [(dm_channel.id, ana.clone())]
        );

        // Caching again or announcing again keeps it announced, and is not new.
        for announced in [false, true] {
            assert!(
                !upsert_remote_membership(&pool, &membership(&ana), announced)
                    .await
                    .unwrap()
            );
        }
        assert_eq!(
            get_remote_members(&pool, &dm_channel_ref).await.unwrap(),
            std::slice::from_ref(&ana)
        );

        // An announcement of a membership is new, whether or not it was
        // cached.
        for membership in [membership(&ben), added] {
            assert!(
                upsert_remote_membership(&pool, &membership, true)
                    .await
                    .unwrap()
            );
        }
        assert_eq!(
            get_remote_members(&pool, &dm_channel_ref)
                .await
                .unwrap()
                .len(),
            3
        );
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }
}
