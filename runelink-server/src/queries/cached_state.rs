//! What this host has cached of other hosts' state, and what they have cached
//! of this host's, by version.

use runelink_types::{
    cached_state::{
        CachedDmChannel, CachedMember, CachedServer, CachedState, CachedUser,
    },
    channel::TextChannelId,
    dm_channel::DmChannelId,
    host::Host,
    invite::Timestamp,
    server::ServerId,
};
use sqlx::{PgConnection, types::Json};
use std::collections::HashMap;

use crate::error::ApiResult;

/// `host`'s users that this host has records of.
pub async fn get_users(
    conn: &mut PgConnection,
    host: &Host,
) -> ApiResult<Vec<CachedUser>> {
    let users = sqlx::query_as!(
        CachedUser,
        "SELECT name, created_at, updated_at FROM users WHERE host = $1",
        host.as_str(),
    )
    .fetch_all(conn)
    .await?;
    Ok(users)
}

/// The versions of what else this host has cached from `host`.
pub async fn get(
    conn: &mut PgConnection,
    host: &Host,
) -> ApiResult<CachedState> {
    let host = host.as_str();
    let servers = sqlx::query_as!(
        CachedServer,
        r#"
        SELECT id, remote_updated_at AS updated_at
        FROM cached_remote_servers
        WHERE host = $1
        "#,
        host,
    )
    .fetch_all(&mut *conn)
    .await?;
    let server_members = sqlx::query_as!(
        CachedMember::<ServerId>,
        r#"
        SELECT remote_server_id AS owner_id, user_name AS name,
            remote_updated_at AS updated_at
        FROM user_remote_server_memberships
        WHERE remote_server_host = $1
        "#,
        host,
    )
    .fetch_all(&mut *conn)
    .await?;
    let dm_channels = sqlx::query_as!(
        CachedDmChannel,
        r#"
        SELECT id, remote_updated_at AS updated_at, latest_message_created_at
        FROM cached_remote_dm_channels
        WHERE host = $1
        "#,
        host,
    )
    .fetch_all(&mut *conn)
    .await?;
    // Without those that aren't announced, so that their host announces them
    // if it stored them.
    let dm_members = sqlx::query_as!(
        CachedMember::<DmChannelId>,
        r#"
        SELECT remote_dm_channel_id AS owner_id, user_name AS name,
            remote_updated_at AS updated_at
        FROM user_remote_dm_channel_memberships
        WHERE remote_dm_channel_host = $1 AND announced
        "#,
        host,
    )
    .fetch_all(&mut *conn)
    .await?;
    Ok(CachedState {
        servers,
        server_members,
        dm_channels,
        dm_members,
    })
}

/// Something of this host's that a peer should have cached.
#[derive(Debug, PartialEq)]
pub enum Cacheable {
    /// A user of this host, by name.
    User(String),
    Server(ServerId),
    /// The peer's user with the name in a server.
    ServerMember(ServerId, String),
    DmChannel(DmChannelId),
    DmMember(DmChannelId, String),
}

/// The users of this host, `local`, out of the listed accounts, that are newer
/// than what was listed.
pub async fn find_newer_users(
    conn: &mut PgConnection,
    local: &Host,
    cached: &[CachedUser],
) -> ApiResult<Vec<Cacheable>> {
    let names = sqlx::query_scalar!(
        r#"
        SELECT DISTINCT name AS "name!"
        FROM users
        JOIN jsonb_to_recordset($2) AS cached(
            name TEXT, created_at TIMESTAMPTZ, updated_at TIMESTAMPTZ
        ) USING (name, created_at)
        WHERE host = $1 AND users.updated_at > cached.updated_at
        "#,
        local.as_str(),
        Json(cached) as _,
    )
    .fetch_all(conn)
    .await?;
    Ok(names.into_iter().map(Cacheable::User).collect())
}

/// What is newer on this host than what `peer` has cached of it, or is missing
/// there, in an order to send it in. This only includes servers and DM
/// channels that `peer`'s users are in, whatever it listed.
pub async fn find_newer(
    conn: &mut PgConnection,
    peer: &Host,
    cached: &CachedState,
) -> ApiResult<Vec<Cacheable>> {
    let peer = peer.as_str();
    let servers = sqlx::query_scalar!(
        r#"
        SELECT DISTINCT id AS "id!: ServerId"
        FROM servers
        JOIN jsonb_to_recordset($2) AS cached(
            id UUID, updated_at TIMESTAMPTZ
        ) USING (id)
        WHERE servers.updated_at > cached.updated_at AND EXISTS (
            SELECT FROM server_users
            WHERE server_id = servers.id AND user_host = $1
        )
        "#,
        peer,
        Json(&cached.servers) as _,
    )
    .fetch_all(&mut *conn)
    .await?;
    // `peer` only accepts those it lacks within a day of the user asking to
    // join, which updates even a membership that they already have.
    let server_members = sqlx::query!(
        r#"
        SELECT DISTINCT m.server_id AS "server_id!: ServerId",
            m.user_name AS "user_name!"
        FROM server_users m
        LEFT JOIN jsonb_to_recordset($2) AS cached(
            owner_id UUID, name TEXT, updated_at TIMESTAMPTZ
        ) ON cached.owner_id = m.server_id AND cached.name = m.user_name
        WHERE m.user_host = $1 AND m.updated_at
            > COALESCE(cached.updated_at, NOW() - INTERVAL '1 day')
        "#,
        peer,
        Json(&cached.server_members) as _,
    )
    .fetch_all(&mut *conn)
    .await?;
    let dm_channels = sqlx::query_scalar!(
        r#"
        SELECT DISTINCT id AS "id!: DmChannelId"
        FROM dm_channels
        JOIN jsonb_to_recordset($2) AS cached(
            id UUID, updated_at TIMESTAMPTZ
        ) USING (id)
        WHERE dm_channels.updated_at > cached.updated_at AND EXISTS (
            SELECT FROM dm_channel_members
            WHERE dm_channel_id = dm_channels.id AND user_host = $1
        )
        "#,
        peer,
        Json(&cached.dm_channels) as _,
    )
    .fetch_all(&mut *conn)
    .await?;
    let dm_members = sqlx::query!(
        r#"
        SELECT DISTINCT m.dm_channel_id AS "dm_channel_id!: DmChannelId",
            m.user_name AS "user_name!"
        FROM dm_channel_members m
        LEFT JOIN jsonb_to_recordset($2) AS cached(
            owner_id UUID, name TEXT, updated_at TIMESTAMPTZ
        ) ON cached.owner_id = m.dm_channel_id AND cached.name = m.user_name
        WHERE m.user_host = $1
            AND (cached.name IS NULL OR m.updated_at > cached.updated_at)
        "#,
        peer,
        Json(&cached.dm_members) as _,
    )
    .fetch_all(&mut *conn)
    .await?;
    let servers = servers.into_iter().map(Cacheable::Server);
    let server_members = server_members
        .into_iter()
        .map(|row| Cacheable::ServerMember(row.server_id, row.user_name));
    let dm_channels = dm_channels.into_iter().map(Cacheable::DmChannel);
    let dm_members = dm_members
        .into_iter()
        .map(|row| Cacheable::DmMember(row.dm_channel_id, row.user_name));
    Ok(servers
        .chain(server_members)
        .chain(dm_channels)
        .chain(dm_members)
        .collect())
}

/// When the latest message was created in each local DM channel that `peer`'s
/// users are in, by its text channel, unless `peer` has cached it.
pub async fn find_later_dm_messages(
    conn: &mut PgConnection,
    peer: &Host,
    cached: &[CachedDmChannel],
) -> ApiResult<HashMap<TextChannelId, Timestamp>> {
    let rows = sqlx::query!(
        r#"
        SELECT d.text_channel_id AS "text_channel_id!: TextChannelId",
            latest.created_at AS "created_at!"
        FROM dm_channels d
        CROSS JOIN LATERAL (
            SELECT created_at
            FROM messages
            WHERE text_channel_id = d.text_channel_id
            ORDER BY created_at DESC, id DESC
            LIMIT 1
        ) latest
        LEFT JOIN jsonb_to_recordset($2) AS cached(
            id UUID, latest_message_created_at TIMESTAMPTZ
        ) USING (id)
        WHERE EXISTS (
                SELECT FROM dm_channel_members
                WHERE dm_channel_id = d.id AND user_host = $1
            )
            AND (cached.latest_message_created_at IS NULL
                OR latest.created_at > cached.latest_message_created_at)
        "#,
        peer.as_str(),
        Json(cached) as _,
    )
    .fetch_all(conn)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.text_channel_id, Timestamp(row.created_at)))
        .collect())
}

#[cfg(test)]
mod tests {
    use sqlx::Connection;
    use time::{Duration, OffsetDateTime};
    use uuid::Uuid;

    use super::*;

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn peers_only_hear_of_newer_state_that_is_theirs_to_have() {
        let mut conn = PgConnection::connect(
            &std::env::var("DATABASE_URL")
                .expect("Set DATABASE_URL to a migrated test database"),
        )
        .await
        .unwrap();
        let mut tx = conn.begin().await.unwrap();
        let local = Host::parse("sync-test.local.example").unwrap();
        let peer = Host::parse("sync-test.peer.example").unwrap();
        for host in [&local, &peer] {
            sqlx::query("INSERT INTO users (name, host) VALUES ('ana', $1)")
                .bind(host.as_str())
                .execute(&mut *tx)
                .await
                .unwrap();
        }
        let mut server_ids = Vec::new();
        for _ in 0..2 {
            let id: Uuid = sqlx::query_scalar(
                "INSERT INTO servers (title, visibility, discoverable)
                VALUES ('test', 'private', FALSE) RETURNING id",
            )
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            server_ids.push(ServerId::from(id));
        }
        let [shared, other] = server_ids[..] else {
            unreachable!()
        };
        sqlx::query(
            "INSERT INTO server_users (server_id, user_name, user_host, role)
            VALUES ($1, 'ana', $2, 'member')",
        )
        .bind(shared.as_uuid())
        .bind(peer.as_str())
        .execute(&mut *tx)
        .await
        .unwrap();
        // Everything was inserted in this transaction, so at the same time.
        let now: OffsetDateTime = sqlx::query_scalar("SELECT NOW()")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
        let before = now - Duration::SECOND;
        // Another account had the name before.
        for (created_at, updated_at, is_newer) in [
            (now, now, false),
            (now, before, true),
            (before, before, false),
        ] {
            let cached = CachedUser {
                name: "ana".into(),
                created_at,
                updated_at,
            };
            let listed_twice = [cached.clone(), cached];
            let newer = find_newer_users(&mut tx, &local, &listed_twice)
                .await
                .unwrap();
            let expected = is_newer.then(|| Cacheable::User("ana".into()));
            assert_eq!(newer, Vec::from_iter(expected));
        }

        let cached = |updated_at| CachedState {
            servers: [shared, other, shared]
                .map(|id| CachedServer { id, updated_at })
                .into(),
            server_members: vec![CachedMember {
                owner_id: shared,
                name: "ana".into(),
                updated_at,
            }],
            ..CachedState::default()
        };
        let server = Cacheable::Server(shared);
        let member = Cacheable::ServerMember(shared, "ana".into());
        for (cached, expected) in [
            (cached(now), vec![]),
            (cached(before), vec![&server, &member]),
            (CachedState::default(), vec![&member]),
        ] {
            let newer = find_newer(&mut tx, &peer, &cached).await.unwrap();
            assert_eq!(newer.iter().collect::<Vec<_>>(), expected);
        }

        // The peer no longer accepts one it still lacks after a day.
        sqlx::query(
            "UPDATE server_users SET updated_at = NOW() - INTERVAL '1 day'
            WHERE user_host = $1",
        )
        .bind(peer.as_str())
        .execute(&mut *tx)
        .await
        .unwrap();
        let cached = CachedState::default();
        assert_eq!(find_newer(&mut tx, &peer, &cached).await.unwrap(), []);
    }
}
