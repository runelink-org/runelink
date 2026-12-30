use runelink_types::{
    host::Host,
    server::{
        NewServer, Server, ServerId, ServerPreview, ServerRef, ServerUpdate,
        ServerVisibility,
    },
    user::UserRef,
};
use sqlx::{PgConnection, PgExecutor};
use time::OffsetDateTime;

use crate::{
    config::HostConfig,
    db::DbPool,
    error::{ApiError, ApiResult},
};

#[derive(sqlx::FromRow, Debug)]
struct LocalServerRow {
    pub id: ServerId,
    pub title: String,
    pub description: Option<String>,
    pub visibility: ServerVisibility,
    pub discoverable: bool,
    pub created_at: OffsetDateTime,
    pub updated_at: OffsetDateTime,
    // No 'host' field
}

impl LocalServerRow {
    fn into_server(self, config: &HostConfig) -> Server {
        Server {
            id: self.id,
            host: config.public_host().clone(),
            title: self.title,
            description: self.description,
            visibility: self.visibility,
            discoverable: self.discoverable,
            created_at: self.created_at,
            updated_at: self.updated_at,
        }
    }
}

pub async fn insert(
    executor: impl PgExecutor<'_>,
    config: &HostConfig,
    server_id: ServerId,
    new_server: &NewServer,
) -> ApiResult<Server> {
    super::check_text(
        Some(&new_server.title),
        new_server.description.as_deref(),
    )?;
    let row = sqlx::query_as!(
        LocalServerRow,
        r#"
        INSERT INTO servers (id, title, description, visibility, discoverable)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING id, title, description, created_at, updated_at,
            visibility AS "visibility: ServerVisibility", discoverable
        "#,
        server_id.as_uuid(),
        new_server.title,
        new_server.description,
        new_server.visibility as ServerVisibility,
        new_server
            .discoverable
            .unwrap_or(new_server.visibility.default_discoverable()),
    )
    .fetch_one(executor)
    .await?;
    Ok(row.into_server(config))
}

/// Whether anyone may know that a server exists, as [`Server::is_listed`] says,
/// if it does.
pub async fn is_listed(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
) -> ApiResult<bool> {
    let is_listed = sqlx::query_scalar!(
        r#"
        SELECT visibility = 'public' OR discoverable AS "is_listed!"
        FROM servers
        WHERE id = $1
        "#,
        server_id.as_uuid(),
    )
    .fetch_optional(executor)
    .await?;
    Ok(is_listed.unwrap_or(false))
}

/// Cache a remote server, unless a newer version is cached.
pub async fn upsert_remote(
    executor: impl PgExecutor<'_>,
    server: &Server,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        INSERT INTO cached_remote_servers (
            id, host, title, description, remote_created_at,
            remote_updated_at, visibility, discoverable, synced_at
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, NOW())
        ON CONFLICT (host, id) DO UPDATE
            SET title = EXCLUDED.title,
                description = EXCLUDED.description,
                remote_created_at = EXCLUDED.remote_created_at,
                remote_updated_at = EXCLUDED.remote_updated_at,
                visibility = EXCLUDED.visibility,
                discoverable = EXCLUDED.discoverable,
                synced_at = NOW()
        WHERE cached_remote_servers.remote_updated_at <= EXCLUDED.remote_updated_at
        "#,
        server.id.as_uuid(),
        server.host.as_str(),
        server.title,
        server.description,
        server.created_at,
        server.updated_at,
        server.visibility as ServerVisibility,
        server.discoverable,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Update a cached remote server, unless a newer version is cached. Servers
/// that are not cached stay that way. Returns whether it was updated.
pub async fn update_remote(pool: &DbPool, server: &Server) -> ApiResult<bool> {
    let result = sqlx::query!(
        r#"
        UPDATE cached_remote_servers
        SET title = $3,
            description = $4,
            remote_created_at = $5,
            remote_updated_at = $6,
            visibility = $7,
            discoverable = $8,
            synced_at = NOW()
        WHERE host = $1 AND id = $2 AND remote_updated_at <= $6
        "#,
        server.host.as_str(),
        server.id.as_uuid(),
        server.title,
        server.description,
        server.created_at,
        server.updated_at,
        server.visibility as ServerVisibility,
        server.discoverable,
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

/// The hosts whose users, servers, or DM channels this host has records of.
pub async fn get_cached_hosts(
    executor: impl PgExecutor<'_>,
    config: &HostConfig,
) -> ApiResult<Vec<Host>> {
    let hosts = sqlx::query_scalar!(
        r#"
        SELECT host AS "host!: Host" FROM users WHERE host <> $1
        UNION
        SELECT host FROM cached_remote_servers
        UNION
        SELECT host FROM cached_remote_dm_channels
        "#,
        config.public_host().as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(hosts)
}

/// Forget `host`'s cached servers that no local user is in anymore, which
/// includes those it deleted without this host hearing.
pub async fn delete_unused_remote(pool: &DbPool, host: &Host) -> ApiResult<()> {
    let mut tx = pool.begin().await?;
    // Waits for anyone joining one of them, whose membership only the next
    // statement would see
    sqlx::query!(
        "SELECT id FROM cached_remote_servers WHERE host = $1
        ORDER BY id FOR UPDATE",
        host.as_str(),
    )
    .fetch_all(&mut *tx)
    .await?;
    sqlx::query!(
        r#"
        DELETE FROM cached_remote_servers s
        WHERE host = $1 AND NOT EXISTS (
            SELECT FROM user_remote_server_memberships m
            WHERE m.remote_server_host = s.host AND m.remote_server_id = s.id
        )
        "#,
        host.as_str(),
    )
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

pub async fn delete_remote(
    pool: &DbPool,
    server_ref: &ServerRef,
) -> ApiResult<()> {
    sqlx::query!(
        "DELETE FROM cached_remote_servers WHERE host = $1 AND id = $2",
        server_ref.host.as_str(),
        server_ref.id.as_uuid(),
    )
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn get_by_id(
    executor: impl PgExecutor<'_>,
    config: &HostConfig,
    server_id: ServerId,
) -> ApiResult<Server> {
    let row = sqlx::query_as!(
        LocalServerRow,
        r#"
        SELECT id, title, description, created_at, updated_at,
            visibility AS "visibility: ServerVisibility", discoverable
        FROM servers
        WHERE id = $1
        "#,
        server_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    Ok(row.into_server(config))
}

/// The servers here that a user is in.
pub async fn list_by_member(
    executor: impl PgExecutor<'_>,
    config: &HostConfig,
    user_ref: &UserRef,
) -> ApiResult<Vec<Server>> {
    let rows = sqlx::query_as!(
        LocalServerRow,
        r#"
        SELECT id, title, description, s.created_at, s.updated_at,
            visibility AS "visibility: ServerVisibility", discoverable
        FROM servers s
        JOIN server_users u ON u.server_id = s.id
        WHERE u.user_name = $1 AND u.user_host = $2
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| row.into_server(config))
        .collect())
}

pub async fn get_discoverable(
    pool: &DbPool,
    config: &HostConfig,
) -> ApiResult<Vec<ServerPreview>> {
    let rows = sqlx::query_as!(
        LocalServerRow,
        r#"
        SELECT id, title, description, created_at, updated_at,
            visibility AS "visibility: ServerVisibility", discoverable
        FROM servers
        WHERE discoverable
        "#,
    )
    .fetch_all(pool)
    .await?;
    let servers = rows
        .into_iter()
        .map(|row| row.into_server(config).into())
        .collect();
    Ok(servers)
}

pub async fn delete(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
) -> ApiResult<()> {
    let result =
        sqlx::query!("DELETE FROM servers WHERE id = $1;", server_id.as_uuid())
            .execute(executor)
            .await?;
    if result.rows_affected() == 0 {
        return Err(ApiError::NotFound);
    }
    Ok(())
}

pub async fn update(
    conn: &mut PgConnection,
    config: &HostConfig,
    server_id: ServerId,
    update: &ServerUpdate,
) -> ApiResult<Server> {
    super::check_text(
        update.title.as_deref(),
        update.description.as_ref().and_then(Option::as_deref),
    )?;
    let mut row = sqlx::query_as::<_, LocalServerRow>(
        "SELECT * FROM servers WHERE id = $1",
    )
    .bind(server_id)
    .fetch_one(&mut *conn)
    .await?;
    if row.updated_at != update.expected_updated_at {
        return Err(ApiError::Conflict(
            "Resource changed. Reload it before saving.".into(),
        ));
    }
    let title = update.title.as_ref().unwrap_or(&row.title);
    let description = update.description.as_ref().unwrap_or(&row.description);
    let visibility = update.visibility.unwrap_or(row.visibility);
    let discoverable =
        update
            .discoverable
            .unwrap_or(if visibility == row.visibility {
                row.discoverable
            } else {
                visibility.default_discoverable()
            });
    if title != &row.title
        || description != &row.description
        || visibility != row.visibility
        || discoverable != row.discoverable
    {
        row = sqlx::query_as::<_, LocalServerRow>(
            r#"
            UPDATE servers
            SET title = $2, description = $3, visibility = $4, discoverable = $5
            WHERE id = $1
            RETURNING *
            "#,
        )
        .bind(server_id)
        .bind(title)
        .bind(description)
        .bind(visibility)
        .bind(discoverable)
        .fetch_one(&mut *conn)
        .await?;
    }
    Ok(row.into_server(config))
}
