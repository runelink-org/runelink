#![allow(dead_code)]

use std::collections::{HashMap, HashSet};

use runelink_types::{
    channel::{TextChannelOwner, TextChannelOwnerRef},
    dm_channel::{DmChannelId, DmChannelRef},
    host::Host,
    profile::Profile,
    server::{
        FullServerMembership, Server, ServerId, ServerMember, ServerMembership,
        ServerRef, ServerRole, ServerVisibility,
    },
    user::{User, UserRef},
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection, PgExecutor, types::Json};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{channels, dm_channels};
use crate::{
    config::HostConfig,
    db::DbPool,
    error::{ApiError, ApiResult},
};

/// An intermediate type needed because of sqlx limitations
#[derive(Clone, Debug, Serialize, Deserialize, FromRow)]
struct ServerMemberRow {
    pub user: Option<Json<User>>,
    pub profile: Option<Json<Profile>>,
    pub role: ServerRole,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl TryFrom<ServerMemberRow> for ServerMember {
    type Error = ApiError;

    fn try_from(row: ServerMemberRow) -> Result<Self, Self::Error> {
        let user = row.user.ok_or(ApiError::Internal("User is null".into()))?.0;
        Ok(ServerMember {
            user,
            profile: row.profile.map(|profile| profile.0),
            role: row.role,
            joined_at: row.created_at,
            updated_at: row.updated_at,
        })
    }
}

#[derive(sqlx::FromRow, Debug)]
struct ServerMembershipRow {
    server_id: Option<ServerId>,
    server_title: Option<String>,
    server_description: Option<String>,
    server_visibility: Option<ServerVisibility>,
    server_discoverable: Option<bool>,
    server_host_from_db: Option<Host>,
    server_created_at: Option<OffsetDateTime>,
    server_updated_at: Option<OffsetDateTime>,
    user_name: Option<String>,
    user_host: Option<Host>,
    role: Option<ServerRole>,
    created_at: Option<OffsetDateTime>,
    updated_at: Option<OffsetDateTime>,
    synced_at: Option<OffsetDateTime>,
    /// Only to sort by
    position: Option<i32>,
}

impl ServerMembershipRow {
    fn try_into_server_membership(
        self,
        config: &HostConfig,
    ) -> ApiResult<ServerMembership> {
        let server_host = self
            .server_host_from_db
            .unwrap_or_else(|| config.public_host().clone());

        // Needed because of weird sqlx limitations (or misuse)
        let get_error = || ApiError::Internal("Sqlx conversion error".into());
        Ok(ServerMembership {
            server: Server {
                id: self.server_id.ok_or_else(get_error)?,
                title: self.server_title.ok_or_else(get_error)?,
                description: self.server_description,
                visibility: self.server_visibility.ok_or_else(get_error)?,
                discoverable: self.server_discoverable.ok_or_else(get_error)?,
                host: server_host,
                created_at: self.server_created_at.ok_or_else(get_error)?,
                updated_at: self.server_updated_at.ok_or_else(get_error)?,
            },
            user_ref: UserRef::new(
                self.user_name.ok_or_else(get_error)?,
                self.user_host.ok_or_else(get_error)?,
            ),
            role: self.role.ok_or_else(get_error)?,
            joined_at: self.created_at.ok_or_else(get_error)?,
            updated_at: self.updated_at.ok_or_else(get_error)?,
            synced_at: self.synced_at,
        })
    }
}

pub async fn insert_local(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    user_ref: &UserRef,
    role: ServerRole,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        INSERT INTO server_users (server_id, user_name, user_host, role)
        VALUES ($1, $2, $3, $4)
        "#,
        server_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
        role as ServerRole,
    )
    .execute(executor)
    .await?;
    Ok(())
}

pub async fn update_local(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    user_ref: &UserRef,
    role: ServerRole,
) -> ApiResult<()> {
    let result = sqlx::query!(
        r#"
        UPDATE server_users SET role = $4
        WHERE server_id = $1 AND user_name = $2 AND user_host = $3
        "#,
        server_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
        role as ServerRole,
    )
    .execute(executor)
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(())
}

/// Cache a local user's membership of a remote server, unless a newer version
/// is cached. Returns whether it was not cached before.
pub async fn insert_remote(
    executor: impl PgExecutor<'_>,
    membership: &ServerMembership,
) -> ApiResult<bool> {
    // Rows that a conflict updates have a nonzero `xmax`.
    let inserted = sqlx::query_scalar!(
        r#"
        INSERT INTO user_remote_server_memberships (
            user_name, user_host, remote_server_host, remote_server_id, role,
            remote_created_at, remote_updated_at, synced_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, NOW())
        ON CONFLICT (
            user_name, user_host, remote_server_host, remote_server_id
        ) DO UPDATE
            SET role = EXCLUDED.role,
                remote_created_at = EXCLUDED.remote_created_at,
                remote_updated_at = EXCLUDED.remote_updated_at,
                synced_at = NOW()
        WHERE user_remote_server_memberships.remote_updated_at
            <= EXCLUDED.remote_updated_at
        RETURNING (xmax = 0) AS "inserted!"
        "#,
        membership.user_ref.name,
        membership.user_ref.host.as_str(),
        membership.server.host.as_str(),
        membership.server.id.as_uuid(),
        membership.role as ServerRole,
        membership.joined_at,
        membership.updated_at,
    )
    .fetch_optional(executor)
    .await?;
    Ok(inserted.unwrap_or(false))
}

/// Note that a local user asked to join a server on another host, or to create
/// one there, which has no ID yet. Returns an ID to forget this with.
pub async fn insert_pending_join(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
    server_host: &Host,
    server_id: Option<ServerId>,
) -> ApiResult<Uuid> {
    let id = sqlx::query_scalar!(
        r#"
        WITH expired AS (
            DELETE FROM pending_remote_joins
            WHERE created_at <= NOW() - INTERVAL '1 day'
        )
        INSERT INTO pending_remote_joins (
            user_name, user_host, server_host, server_id
        )
        VALUES ($1, $2, $3, $4)
        RETURNING id
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        server_host.as_str(),
        server_id.map(Uuid::from),
    )
    .fetch_one(executor)
    .await?;
    Ok(id)
}

/// Forget that a user asked to join or create a server on another host.
pub async fn delete_pending_join(
    executor: impl PgExecutor<'_>,
    id: Uuid,
) -> ApiResult<()> {
    sqlx::query!("DELETE FROM pending_remote_joins WHERE id = $1", id)
        .execute(executor)
        .await?;
    Ok(())
}

/// Whether a local user is in a server on another host as far as this host
/// knows, or asked to be within the last day, which this uses up. If not, its
/// host added them without being asked.
pub async fn accepts_remote(
    conn: &mut PgConnection,
    membership: &ServerMembership,
) -> ApiResult<bool> {
    let user_ref = &membership.user_ref;
    let server_ref = &membership.server.to_ref();
    let joined = sqlx::query!(
        r#"
        DELETE FROM pending_remote_joins
        WHERE user_name = $1 AND user_host = $2 AND server_host = $3
            AND server_id = $4 AND created_at > NOW() - INTERVAL '1 day'
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        server_ref.host.as_str(),
        server_ref.id.as_uuid(),
    )
    .execute(&mut *conn)
    .await?;
    if joined.rows_affected() > 0
        || find_remote_role(&mut *conn, user_ref, server_ref)
            .await?
            .is_some()
    {
        return Ok(true);
    }
    // Only its creator joined a server at the moment it was created. Another
    // that they joined must not use up what the created one is accepted for.
    if membership.joined_at != membership.server.created_at {
        return Ok(false);
    }
    let created = sqlx::query!(
        r#"
        DELETE FROM pending_remote_joins
        WHERE id = (
            SELECT id FROM pending_remote_joins
            WHERE user_name = $1 AND user_host = $2 AND server_host = $3
                AND server_id IS NULL
                AND created_at > NOW() - INTERVAL '1 day'
            LIMIT 1
            FOR UPDATE
        )
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        server_ref.host.as_str(),
    )
    .execute(&mut *conn)
    .await?;
    Ok(created.rows_affected() > 0)
}

/// A local user's role in a cached server of another host, if they are in it.
pub async fn find_remote_role(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
    server_ref: &ServerRef,
) -> ApiResult<Option<ServerRole>> {
    let role = sqlx::query_scalar!(
        r#"
        SELECT role AS "role: ServerRole"
        FROM user_remote_server_memberships
        WHERE user_name = $1 AND user_host = $2
            AND remote_server_host = $3 AND remote_server_id = $4
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        server_ref.host.as_str(),
        server_ref.id.as_uuid(),
    )
    .fetch_optional(executor)
    .await?;
    Ok(role)
}

pub async fn get_local_member_by_user_and_server(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    user_ref: UserRef,
) -> ApiResult<ServerMember> {
    sqlx::query_as!(
        ServerMemberRow,
        r#"
        SELECT
            to_jsonb(u) - 'bio' AS "user: Json<User>",
            to_jsonb(p) - 'bio' AS "profile: Json<Profile>",
            su.role AS "role: ServerRole",
            su.created_at,
            su.updated_at
        FROM users u
        JOIN server_users su ON u.name = su.user_name AND u.host = su.user_host
        LEFT JOIN profiles p
            ON p.server_id = su.server_id
                AND p.user_name = su.user_name AND p.user_host = su.user_host
        WHERE su.server_id = $1 AND su.user_name = $2 AND su.user_host = $3
        ORDER BY u.name, u.host
        "#,
        server_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_one(executor)
    .await?
    .try_into()
}

pub async fn get_members_by_server(
    pool: &DbPool,
    server_id: ServerId,
) -> ApiResult<Vec<ServerMember>> {
    sqlx::query_as!(
        ServerMemberRow,
        r#"
        SELECT
            to_jsonb(u) - 'bio' AS "user: Json<User>",
            to_jsonb(p) - 'bio' AS "profile: Json<Profile>",
            su.role AS "role: ServerRole",
            su.created_at,
            su.updated_at
        FROM users u
        JOIN server_users su ON u.name = su.user_name AND u.host = su.user_host
        LEFT JOIN profiles p
            ON p.server_id = su.server_id
                AND p.user_name = su.user_name AND p.user_host = su.user_host
        WHERE su.server_id = $1
        ORDER BY u.name, u.host
        "#,
        server_id.as_uuid(),
    )
    .fetch_all(pool)
    .await?
    .into_iter()
    .map(ServerMember::try_from)
    .collect()
}

/// The members of a local server and their roles.
pub async fn get_local_roles(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
) -> ApiResult<Vec<(UserRef, ServerRole)>> {
    let rows = sqlx::query!(
        r#"
        SELECT user_name, user_host AS "user_host: Host", role AS "role: ServerRole"
        FROM server_users
        WHERE server_id = $1;
        "#,
        server_id.as_uuid(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (UserRef::new(row.user_name, row.user_host), row.role))
        .collect())
}

/// The user's role in a local server, if they are a member.
pub async fn find_role(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    user_ref: &UserRef,
) -> ApiResult<Option<ServerRole>> {
    let role = sqlx::query_scalar!(
        r#"
        SELECT role AS "role: ServerRole"
        FROM server_users
        WHERE server_id = $1 AND user_name = $2 AND user_host = $3
        "#,
        server_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_optional(executor)
    .await?;
    Ok(role)
}

/// The local servers a user belongs to.
pub async fn get_local_server_ids_for_user(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
) -> ApiResult<Vec<ServerId>> {
    let ids = sqlx::query_scalar!(
        "SELECT server_id FROM server_users WHERE user_name = $1 AND user_host = $2",
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(ids.into_iter().map(Into::into).collect())
}

/// The cached local members of a cached remote server, or `None` for servers
/// that are not cached.
pub async fn get_remote_server_members(
    pool: &DbPool,
    server_ref: &ServerRef,
) -> ApiResult<Option<Vec<UserRef>>> {
    let rows = sqlx::query!(
        r#"
        SELECT
            m.user_name AS "user_name?",
            m.user_host AS "user_host?: Host"
        FROM cached_remote_servers s
        LEFT JOIN user_remote_server_memberships m
            ON m.remote_server_host = s.host AND m.remote_server_id = s.id
        WHERE s.host = $1 AND s.id = $2
        "#,
        server_ref.host.as_str(),
        server_ref.id.as_uuid(),
    )
    .fetch_all(pool)
    .await?;
    if rows.is_empty() {
        return Ok(None);
    }
    let users = rows
        .into_iter()
        .filter_map(|row| Some(UserRef::new(row.user_name?, row.user_host?)))
        .collect();
    Ok(Some(users))
}

/// The names of `host`'s users in each local server they are in.
pub async fn get_local_members_from(
    executor: impl PgExecutor<'_>,
    host: &Host,
) -> ApiResult<HashMap<ServerId, HashSet<String>>> {
    let rows = sqlx::query!(
        r#"
        SELECT server_id, array_agg(user_name) AS "names!"
        FROM server_users
        WHERE user_host = $1
        GROUP BY server_id
        "#,
        host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.server_id.into(), row.names.into_iter().collect()))
        .collect())
}

/// The cached memberships in `host`'s servers.
pub async fn get_remote_on(
    executor: impl PgExecutor<'_>,
    host: &Host,
) -> ApiResult<Vec<(ServerId, UserRef)>> {
    let rows = sqlx::query!(
        r#"
        SELECT remote_server_id, user_name, user_host AS "user_host: Host"
        FROM user_remote_server_memberships
        WHERE remote_server_host = $1
        "#,
        host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            let user_ref = UserRef::new(row.user_name, row.user_host);
            (row.remote_server_id.into(), user_ref)
        })
        .collect())
}

pub async fn get_local_by_user_and_server(
    executor: impl PgExecutor<'_>,
    config: &HostConfig,
    server_id: ServerId,
    user_ref: UserRef,
) -> ApiResult<ServerMembership> {
    let row = sqlx::query!(
        r#"
        SELECT
            s.id,
            s.title,
            s.description,
            s.visibility AS "visibility: ServerVisibility",
            s.discoverable,
            s.created_at AS server_created_at,
            s.updated_at AS server_updated_at,
            su.role AS "role: ServerRole",
            su.created_at AS membership_created_at,
            su.updated_at AS membership_updated_at
        FROM servers s
        JOIN server_users su
            ON s.id = su.server_id
        WHERE s.id = $1
            AND su.user_name = $2 AND su.user_host = $3
        "#,
        server_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_one(executor)
    .await?;

    Ok(ServerMembership {
        server: Server {
            id: row.id.into(),
            host: config.public_host().clone(),
            title: row.title,
            description: row.description,
            visibility: row.visibility,
            discoverable: row.discoverable,
            created_at: row.server_created_at,
            updated_at: row.server_updated_at,
        },
        user_ref,
        role: row.role,
        joined_at: row.membership_created_at,
        updated_at: row.membership_updated_at,
        synced_at: None,
    })
}

/// A membership in a local server, with the user and their server profile.
pub async fn get_full_membership(
    conn: &mut PgConnection,
    config: &HostConfig,
    server_id: ServerId,
    user_ref: &UserRef,
) -> ApiResult<FullServerMembership> {
    let member = get_local_member_by_user_and_server(
        &mut *conn,
        server_id,
        user_ref.clone(),
    )
    .await?;
    let membership =
        get_local_by_user_and_server(conn, config, server_id, user_ref.clone())
            .await?;
    Ok(membership.as_full(member.user, member.profile))
}

/// A home user's memberships, in the order they keep their servers in.
pub async fn get_by_user(
    pool: &DbPool,
    config: &HostConfig,
    user_ref: UserRef,
) -> ApiResult<Vec<ServerMembership>> {
    let rows = sqlx::query_as!(
        ServerMembershipRow,
        r#"
        -- Local server memberships
        SELECT
            s.id AS "server_id: ServerId",
            s.title AS server_title,
            s.description AS server_description,
            s.visibility AS "server_visibility: ServerVisibility",
            s.discoverable AS server_discoverable,
            NULL::TEXT AS "server_host_from_db: Host",
            s.created_at AS server_created_at,
            s.updated_at AS server_updated_at,
            su.user_name AS user_name,
            su.user_host AS "user_host: Host",
            su.role AS "role!: Option<ServerRole>",
            su.created_at,
            su.updated_at,
            NULL::TIMESTAMPTZ AS synced_at,
            su.position
        FROM servers s
        JOIN server_users su ON s.id = su.server_id
        WHERE su.user_name = $1 AND su.user_host = $2

        UNION ALL

        -- Cached remote server memberships
        SELECT
            crs.id AS "server_id: ServerId",
            crs.title AS server_title,
            crs.description AS server_description,
            crs.visibility AS server_visibility,
            crs.discoverable AS server_discoverable,
            crs.host AS server_host_from_db,
            crs.remote_created_at AS server_created_at,
            crs.remote_updated_at AS server_updated_at,
            ursm.user_name AS user_name,
            ursm.user_host AS user_host,
            ursm.role AS "role!: Option<ServerRole>",
            ursm.remote_created_at AS created_at,
            ursm.remote_updated_at AS updated_at,
            ursm.synced_at AS synced_at,
            ursm.position
        FROM cached_remote_servers crs
        JOIN user_remote_server_memberships ursm
            ON crs.host = ursm.remote_server_host
                AND crs.id = ursm.remote_server_id
        WHERE ursm.user_name = $1 AND ursm.user_host = $2

        ORDER BY position NULLS LAST, created_at, "server_id: ServerId"
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_all(pool)
    .await?;

    rows.into_iter()
        .map(|row| row.try_into_server_membership(config))
        .collect()
}

/// Store the order that a home user keeps the servers they are in.
pub async fn update_positions(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
    server_refs: &[ServerRef],
) -> ApiResult<()> {
    let hosts: Vec<_> = server_refs
        .iter()
        .map(|server_ref| server_ref.host.to_string())
        .collect();
    let ids: Vec<_> = server_refs
        .iter()
        .map(|server_ref| server_ref.id.as_uuid())
        .collect();
    // The user's host is this one, which owns the local servers.
    sqlx::query!(
        r#"
        WITH placed AS (
            SELECT host, id, (ordinality - 1)::INTEGER AS position
            FROM UNNEST($3::TEXT[], $4::UUID[])
                WITH ORDINALITY AS p (host, id, ordinality)
        ), placed_local AS (
            UPDATE server_users su SET position = p.position
            FROM placed p
            WHERE su.user_name = $1 AND su.user_host = $2
                AND p.host = $2 AND su.server_id = p.id
        )
        UPDATE user_remote_server_memberships m SET position = p.position
        FROM placed p
        WHERE m.user_name = $1 AND m.user_host = $2
            AND m.remote_server_host = p.host AND m.remote_server_id = p.id
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        &hosts,
        &ids,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Delete a local server membership, along with the user's unused invites.
pub async fn delete_local(
    conn: &mut PgConnection,
    server_id: ServerId,
    user_ref: UserRef,
) -> ApiResult<()> {
    let result = sqlx::query!(
        r#"
        DELETE FROM server_users
        WHERE server_id = $1 AND user_name = $2 AND user_host = $3
        "#,
        server_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
    )
    .execute(&mut *conn)
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    super::invites::revoke_unused_for(conn, server_id, &user_ref).await
}

pub async fn delete_remote(
    pool: &DbPool,
    server_ref: &ServerRef,
    user_ref: UserRef,
) -> ApiResult<()> {
    let result = sqlx::query!(
        r#"
        DELETE FROM user_remote_server_memberships
        WHERE remote_server_host = $1 AND remote_server_id = $2
            AND user_name = $3 AND user_host = $4
        "#,
        server_ref.host.as_str(),
        server_ref.id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
    )
    .execute(pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(())
}

/// The local servers and DM channels a user is in.
pub async fn get_local_owners_for_user(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
) -> ApiResult<Vec<TextChannelOwner>> {
    let rows = sqlx::query!(
        r#"
        SELECT server_id AS "server_id?", NULL::UUID AS "dm_channel_id?"
        FROM server_users
        WHERE user_name = $1 AND user_host = $2
        UNION ALL
        SELECT NULL, dm_channel_id
        FROM dm_channel_members
        WHERE user_name = $1 AND user_host = $2
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| channels::owner(row.server_id, row.dm_channel_id))
        .collect()
}

/// The members of a local server or DM channel.
pub async fn get_local_members_of(
    executor: impl PgExecutor<'_>,
    owner: TextChannelOwner,
) -> ApiResult<Vec<UserRef>> {
    Ok(match owner {
        TextChannelOwner::Server(server_id) => {
            get_local_roles(executor, server_id)
                .await?
                .into_iter()
                .map(|(user_ref, _)| user_ref)
                .collect()
        }
        TextChannelOwner::DmChannel(dm_channel_id) => {
            dm_channels::get_roles(executor, dm_channel_id)
                .await?
                .into_iter()
                .map(|(user_ref, _)| user_ref)
                .collect()
        }
    })
}

/// The local users cached as members of a remote server, or announced as
/// members of a remote DM channel.
pub async fn get_remote_members_of(
    pool: &DbPool,
    owner_ref: &TextChannelOwnerRef,
) -> ApiResult<Vec<UserRef>> {
    let host = owner_ref.host.clone();
    match owner_ref.id {
        TextChannelOwner::Server(server_id) => Ok(get_remote_server_members(
            pool,
            &ServerRef::new(host, server_id),
        )
        .await?
        .unwrap_or_default()),
        TextChannelOwner::DmChannel(dm_channel_id) => {
            dm_channels::get_remote_members(
                pool,
                &DmChannelRef::new(host, dm_channel_id),
            )
            .await
        }
    }
}

/// The other members of the local servers and DM channels a user is in, or
/// of only the given ones.
pub async fn get_local_co_members(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
    owners: Option<&[TextChannelOwner]>,
) -> ApiResult<Vec<UserRef>> {
    let (server_ids, dm_channel_ids) = match owners {
        Some(owners) => {
            let (server_ids, dm_channel_ids) = split_owners(owners);
            let server_ids = server_ids.iter().map(ServerId::as_uuid);
            let dm_channel_ids =
                dm_channel_ids.iter().map(DmChannelId::as_uuid);
            (
                Some(server_ids.collect::<Vec<_>>()),
                Some(dm_channel_ids.collect::<Vec<_>>()),
            )
        }
        None => (None, None),
    };
    let rows = sqlx::query!(
        r#"
        SELECT
            other.user_name AS "user_name!",
            other.user_host AS "user_host!: Host"
        FROM server_users own
        JOIN server_users other ON other.server_id = own.server_id
        WHERE own.user_name = $1 AND own.user_host = $2
            AND ($3::UUID[] IS NULL OR own.server_id = ANY($3))
            AND NOT (other.user_name = $1 AND other.user_host = $2)
        UNION
        SELECT other.user_name, other.user_host
        FROM dm_channel_members own
        JOIN dm_channel_members other
            ON other.dm_channel_id = own.dm_channel_id
        WHERE own.user_name = $1 AND own.user_host = $2
            AND ($4::UUID[] IS NULL OR own.dm_channel_id = ANY($4))
            AND NOT (other.user_name = $1 AND other.user_host = $2)
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        server_ids.as_deref(),
        dm_channel_ids.as_deref(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| UserRef::new(row.user_name, row.user_host))
        .collect())
}

/// The IDs of the given servers and of the given DM channels.
pub fn split_owners(
    owners: &[TextChannelOwner],
) -> (Vec<ServerId>, Vec<DmChannelId>) {
    let mut server_ids = Vec::new();
    let mut dm_channel_ids = Vec::new();
    for owner in owners {
        match *owner {
            TextChannelOwner::Server(id) => server_ids.push(id),
            TextChannelOwner::DmChannel(id) => dm_channel_ids.push(id),
        }
    }
    (server_ids, dm_channel_ids)
}

/// The hosts of the cached remote servers and announced remote DM channels a
/// local user is in.
pub async fn get_remote_hosts_for_user(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
) -> ApiResult<Vec<Host>> {
    let hosts = sqlx::query_scalar!(
        r#"
        SELECT remote_server_host AS "host!: Host"
        FROM user_remote_server_memberships
        WHERE user_name = $1 AND user_host = $2
        UNION
        SELECT remote_dm_channel_host
        FROM user_remote_dm_channel_memberships
        WHERE user_name = $1 AND user_host = $2 AND announced
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(hosts)
}

/// The cached remote servers and announced remote DM channels a local user is
/// in.
pub async fn get_remote_owner_refs_for_user(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
) -> ApiResult<Vec<TextChannelOwnerRef>> {
    let rows = sqlx::query!(
        r#"
        SELECT
            remote_server_host AS "host!: Host",
            remote_server_id AS "server_id?",
            NULL::UUID AS "dm_channel_id?"
        FROM user_remote_server_memberships
        WHERE user_name = $1 AND user_host = $2
        UNION ALL
        SELECT remote_dm_channel_host, NULL, remote_dm_channel_id
        FROM user_remote_dm_channel_memberships
        WHERE user_name = $1 AND user_host = $2 AND announced
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            let owner = channels::owner(row.server_id, row.dm_channel_id)?;
            Ok(TextChannelOwnerRef::new(row.host, owner))
        })
        .collect()
}

/// The local users who are in a cached remote server or announced remote DM
/// channel on `host`.
pub async fn get_local_users_with_memberships_on(
    executor: impl PgExecutor<'_>,
    host: &Host,
) -> ApiResult<Vec<UserRef>> {
    let rows = sqlx::query!(
        r#"
        SELECT user_name AS "user_name!", user_host AS "user_host!: Host"
        FROM user_remote_server_memberships
        WHERE remote_server_host = $1
        UNION
        SELECT user_name, user_host
        FROM user_remote_dm_channel_memberships
        WHERE remote_dm_channel_host = $1 AND announced
        "#,
        host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| UserRef::new(row.user_name, row.user_host))
        .collect())
}

/// Each local user or member of a local server or DM channel, and each
/// member from `host` who shares a local server or DM channel with them.
pub async fn get_local_co_members_from(
    executor: impl PgExecutor<'_>,
    host: &Host,
) -> ApiResult<Vec<(UserRef, UserRef)>> {
    let rows = sqlx::query!(
        r#"
        SELECT
            member.user_name AS "user_name!",
            member.user_host AS "user_host!: Host",
            peer.user_name AS "peer_name!",
            peer.user_host AS "peer_host!: Host"
        FROM server_users peer
        JOIN server_users member ON member.server_id = peer.server_id
        WHERE peer.user_host = $1
            AND NOT (
                member.user_name = peer.user_name
                AND member.user_host = peer.user_host
            )
        UNION
        SELECT member.user_name, member.user_host, peer.user_name, peer.user_host
        FROM dm_channel_members peer
        JOIN dm_channel_members member
            ON member.dm_channel_id = peer.dm_channel_id
        WHERE peer.user_host = $1
            AND NOT (
                member.user_name = peer.user_name
                AND member.user_host = peer.user_host
            )
        "#,
        host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                UserRef::new(row.user_name, row.user_host),
                UserRef::new(row.peer_name, row.peer_host),
            )
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;
    use uuid::Uuid;

    // One connection with every mutation rolled back, as in the messages
    // tests.
    async fn test_pool() -> PgPool {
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

    async fn user(pool: &PgPool, name: &str, host: &str) -> UserRef {
        sqlx::query("INSERT INTO users (name, host) VALUES ($1, $2)")
            .bind(name)
            .bind(host)
            .execute(pool)
            .await
            .unwrap();
        UserRef::new(name.into(), Host::parse(host).unwrap())
    }

    async fn server(pool: &PgPool, members: &[&UserRef]) -> TextChannelOwner {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO servers (title, visibility, discoverable)
            VALUES ('test', 'public', TRUE) RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        for member in members {
            sqlx::query(
                "INSERT INTO server_users (user_name, user_host, server_id, role)
                VALUES ($1, $2, $3, 'member')",
            )
            .bind(&member.name)
            .bind(member.host.as_str())
            .bind(id)
            .execute(pool)
            .await
            .unwrap();
        }
        TextChannelOwner::Server(id.into())
    }

    async fn dm_channel(
        pool: &PgPool,
        members: &[&UserRef],
    ) -> TextChannelOwner {
        let text_channel_id: Uuid = sqlx::query_scalar(
            "INSERT INTO text_channels DEFAULT VALUES RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO dm_channels (id, kind, text_channel_id)
            VALUES (gen_random_uuid(), 'group', $1) RETURNING id",
        )
        .bind(text_channel_id)
        .fetch_one(pool)
        .await
        .unwrap();
        for member in members {
            sqlx::query(
                "INSERT INTO dm_channel_members
                    (dm_channel_id, user_name, user_host, role)
                VALUES ($1, $2, $3, 'member')",
            )
            .bind(id)
            .bind(&member.name)
            .bind(member.host.as_str())
            .execute(pool)
            .await
            .unwrap();
        }
        TextChannelOwner::DmChannel(id.into())
    }

    fn sorted(mut user_refs: Vec<UserRef>) -> Vec<UserRef> {
        user_refs.sort_by(|a, b| (&a.host, &a.name).cmp(&(&b.host, &b.name)));
        user_refs
    }

    /// Users who share a server or a DM channel see each other's presence,
    /// and no one else does.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn co_members_share_a_server_or_dm_channel() {
        let pool = test_pool().await;
        let ana = user(&pool, "presence-test-ana", "localhost").await;
        let ben = user(&pool, "presence-test-ben", "localhost").await;
        let dan = user(&pool, "presence-test-dan", "b.example").await;
        let eve = user(&pool, "presence-test-eve", "b.example").await;
        let outsider = user(&pool, "presence-test-out", "localhost").await;
        let server = server(&pool, &[&ana, &ben]).await;
        let dm = dm_channel(&pool, &[&ana, &ben, &dan]).await;
        dm_channel(&pool, &[&eve, &outsider]).await;

        for (owners, expected) in [
            (None, vec![ben.clone(), dan.clone()]),
            (Some(vec![dm]), vec![ben.clone(), dan.clone()]),
            (Some(vec![server]), vec![ben.clone()]),
            (Some(vec![]), vec![]),
        ] {
            let co_members =
                get_local_co_members(&pool, &ana, owners.as_deref())
                    .await
                    .unwrap();
            assert_eq!(sorted(co_members), sorted(expected), "{owners:?}");
        }
        assert_eq!(
            sorted_owners(
                get_local_owners_for_user(&pool, &ana).await.unwrap()
            ),
            sorted_owners(vec![server, dm])
        );

        // The peer's users and the local users they share one with
        let from_peer = get_local_co_members_from(
            &pool,
            &Host::parse("b.example").unwrap(),
        )
        .await
        .unwrap();
        for (member, peer) in [(&ana, &dan), (&outsider, &eve)] {
            assert!(from_peer.contains(&(member.clone(), peer.clone())));
        }
        assert!(!from_peer.contains(&(outsider.clone(), dan.clone())));
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }

    /// Hosts that cache a DM channel membership without announcing it get
    /// no statuses for it.
    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn only_announced_dm_channel_memberships_share_presence() {
        let pool = test_pool().await;
        let ana = user(&pool, "presence-test-ana", "localhost").await;
        let peer = Host::parse("b.example").unwrap();
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO cached_remote_dm_channels (
                host, id, kind, text_channel_id, remote_created_at,
                remote_updated_at
            )
            VALUES ($1, gen_random_uuid(), 'group', gen_random_uuid(), NOW(),
                NOW())
            RETURNING id",
        )
        .bind(peer.as_str())
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO user_remote_dm_channel_memberships (
                user_name, user_host, remote_dm_channel_host,
                remote_dm_channel_id, role, announced, remote_created_at,
                remote_updated_at
            )
            VALUES ($1, $2, $3, $4, 'member', FALSE, NOW(), NOW())",
        )
        .bind(&ana.name)
        .bind(ana.host.as_str())
        .bind(peer.as_str())
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
        let owner_ref = TextChannelOwnerRef::new(
            peer.clone(),
            TextChannelOwner::DmChannel(id.into()),
        );

        for announced in [false, true] {
            if announced {
                sqlx::query(
                    "UPDATE user_remote_dm_channel_memberships
                    SET announced = TRUE",
                )
                .execute(&pool)
                .await
                .unwrap();
            }
            let hosts = get_remote_hosts_for_user(&pool, &ana).await.unwrap();
            assert_eq!(hosts.contains(&peer), announced);
            let users = get_local_users_with_memberships_on(&pool, &peer)
                .await
                .unwrap();
            assert_eq!(users.contains(&ana), announced);
            let owner_refs =
                get_remote_owner_refs_for_user(&pool, &ana).await.unwrap();
            assert_eq!(owner_refs.contains(&owner_ref), announced);
            let members =
                get_remote_members_of(&pool, &owner_ref).await.unwrap();
            assert_eq!(members.contains(&ana), announced);
        }
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn users_are_only_in_remote_servers_they_asked_to_join() {
        let pool = test_pool().await;
        let ana = user(&pool, "ana", "local-test").await;
        let peer = Host::parse("peer-test").unwrap();
        let server_ref = ServerRef::new(peer.clone(), ServerId::new());
        let other_ref = ServerRef::new(peer.clone(), ServerId::new());
        let created_at = OffsetDateTime::UNIX_EPOCH;
        let accepts_joined = async |server_ref: &ServerRef, joined_at| {
            let membership = ServerMembership {
                server: Server {
                    id: server_ref.id,
                    host: server_ref.host.clone(),
                    title: "test".into(),
                    description: None,
                    visibility: ServerVisibility::Public,
                    discoverable: true,
                    created_at,
                    updated_at: created_at,
                },
                user_ref: ana.clone(),
                role: ServerRole::Admin,
                joined_at,
                updated_at: joined_at,
                synced_at: None,
            };
            let mut conn = pool.acquire().await.unwrap();
            accepts_remote(&mut conn, &membership).await.unwrap()
        };
        let accepts =
            async |server_ref| accepts_joined(server_ref, created_at).await;
        assert!(!accepts(&server_ref).await);

        // Asking lets them into that server, once.
        let id = Some(server_ref.id);
        insert_pending_join(&pool, &ana, &peer, id).await.unwrap();
        assert!(!accepts(&other_ref).await);
        assert!(accepts(&server_ref).await);
        assert!(!accepts(&server_ref).await);

        // Creating a server lets them into one that the host names, but not
        // into one that existed before they were in it.
        insert_pending_join(&pool, &ana, &peer, None).await.unwrap();
        insert_pending_join(&pool, &ana, &peer, None).await.unwrap();
        let later = created_at + time::Duration::MICROSECOND;
        assert!(!accepts_joined(&server_ref, later).await);
        assert!(accepts(&server_ref).await);
        assert!(accepts(&other_ref).await);
        assert!(!accepts(&other_ref).await);

        // Not after they were refused, or long after asking.
        // Another request to join still counts after one is refused.
        let refused = insert_pending_join(&pool, &ana, &peer, id).await;
        let other = insert_pending_join(&pool, &ana, &peer, id).await;
        delete_pending_join(&pool, refused.unwrap()).await.unwrap();
        assert!(accepts(&server_ref).await);
        delete_pending_join(&pool, other.unwrap()).await.unwrap();
        assert!(!accepts(&server_ref).await);
        for id in [id, None] {
            insert_pending_join(&pool, &ana, &peer, id).await.unwrap();
        }
        sqlx::query(
            "UPDATE pending_remote_joins
            SET created_at = NOW() - INTERVAL '2 days'",
        )
        .execute(&pool)
        .await
        .unwrap();
        assert!(!accepts(&server_ref).await);
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn hosts_are_listed_only_their_own_users() {
        let pool = test_pool().await;
        let ana = user(&pool, "ana", "peer-test").await;
        let ben = user(&pool, "ben", "peer-test").await;
        let cat = user(&pool, "cat", "other-test").await;
        let first = server(&pool, &[&ana, &ben, &cat]).await;
        let second = server(&pool, &[&ben]).await;
        server(&pool, &[&cat]).await;
        let mut listed =
            get_local_members_from(&pool, &ana.host).await.unwrap();
        for (owner, expected) in
            [(first, vec!["ana", "ben"]), (second, vec!["ben"])]
        {
            let TextChannelOwner::Server(id) = owner else {
                unreachable!()
            };
            let expected = expected.into_iter().map(String::from).collect();
            assert_eq!(listed.remove(&id), Some(expected));
        }
        assert!(listed.is_empty());
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }

    fn sorted_owners(
        mut owners: Vec<TextChannelOwner>,
    ) -> Vec<TextChannelOwner> {
        owners.sort_by_key(|owner| match owner {
            TextChannelOwner::Server(id) => id.as_uuid(),
            TextChannelOwner::DmChannel(id) => id.as_uuid(),
        });
        owners
    }
}
