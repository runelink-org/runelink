//! Read positions: the latest message each home user has read in a text
//! channel, whether it is on this host or another. Positions only move
//! forward, which is what keeps concurrent writes for one user safe without
//! an actor.

use runelink_types::{
    channel::{
        ServerChannelId, TextChannelId, TextChannelOwner, TextChannelRef,
    },
    host::Host,
    message::MessageId,
    read_position::{
        MessagePosition, OwnedReadPosition, ReadPosition, ReadPositionSummary,
        UNREAD_COUNT_LIMIT,
    },
    server::ServerRef,
    thread::{ServerThreadId, ServerThreadRef},
    user::UserRef,
};
use sqlx::PgExecutor;
use time::OffsetDateTime;
use uuid::Uuid;

use super::channels;
use crate::error::{ApiError, ApiResult};

/// The read position at a message on this host, with what owns its text
/// channel.
pub async fn locate(
    executor: impl PgExecutor<'_>,
    host: &Host,
    message_id: MessageId,
) -> ApiResult<OwnedReadPosition> {
    let row = sqlx::query!(
        r#"
        SELECT m.text_channel_id AS "text_channel_id!",
            m.created_at AS "created_at!",
            COALESCE(c.server_id, t.server_id) AS "server_id?",
            COALESCE(c.id, t.parent_channel_id) AS "channel_id?",
            t.id AS "thread_id?", d.id AS "dm_channel_id?"
        FROM messages m
        LEFT JOIN server_channels c ON c.text_channel_id = m.text_channel_id
        LEFT JOIN server_threads t ON t.text_channel_id = m.text_channel_id
        LEFT JOIN dm_channels d ON d.text_channel_id = m.text_channel_id
        WHERE m.id = $1
        "#,
        message_id.as_uuid(),
    )
    .fetch_optional(executor)
    .await?
    .ok_or(ApiError::NotFound)?;
    Ok(OwnedReadPosition {
        owner: channels::owner(row.server_id, row.dm_channel_id)?,
        channel_id: row.channel_id.map(Into::into),
        thread_id: row.thread_id.map(Into::into),
        read_position: ReadPosition {
            text_channel_ref: TextChannelRef::new(
                host.clone(),
                row.text_channel_id.into(),
            ),
            message: MessagePosition {
                id: message_id,
                created_at: row.created_at,
            },
        },
    })
}

/// The read positions a new member of an owner on this host starts with: the
/// latest message in each of its text channels that has any, leaving out
/// threads, which they haven't joined.
pub async fn latest(
    executor: impl PgExecutor<'_>,
    host: &Host,
    owner: TextChannelOwner,
) -> ApiResult<Vec<OwnedReadPosition>> {
    let (server_id, dm_channel_id) = owner_ids(owner);
    let rows = sqlx::query!(
        r#"
        WITH channels AS (
            SELECT id AS channel_id, text_channel_id
            FROM server_channels
            WHERE server_id = $1 AND text_channel_id IS NOT NULL
            UNION ALL
            SELECT NULL, text_channel_id
            FROM dm_channels
            WHERE id = $2
        )
        SELECT c.channel_id AS "channel_id?",
            c.text_channel_id AS "text_channel_id!", m.id, m.created_at
        FROM channels c
        CROSS JOIN LATERAL (
            SELECT id, created_at
            FROM messages
            WHERE text_channel_id = c.text_channel_id
            ORDER BY created_at DESC, id DESC
            LIMIT 1
        ) m
        "#,
        server_id,
        dm_channel_id,
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| OwnedReadPosition {
            owner,
            channel_id: row.channel_id.map(Into::into),
            thread_id: None,
            read_position: ReadPosition {
                text_channel_ref: TextChannelRef::new(
                    host.clone(),
                    row.text_channel_id.into(),
                ),
                message: MessagePosition {
                    id: row.id.into(),
                    created_at: row.created_at,
                },
            },
        })
        .collect())
}

/// The latest message up to `before` in each text channel of the servers and
/// DM channels on this host that a user is in. Threads are left out, since
/// only joining one starts a position in it.
pub async fn latest_by_member(
    executor: impl PgExecutor<'_>,
    host: &Host,
    user_ref: &UserRef,
    before: OffsetDateTime,
) -> ApiResult<Vec<OwnedReadPosition>> {
    let rows = sqlx::query!(
        r#"
        WITH channels AS (
            SELECT c.server_id, NULL::UUID AS dm_channel_id,
                c.id AS channel_id, c.text_channel_id
            FROM server_users u
            JOIN server_channels c ON c.server_id = u.server_id
            WHERE u.user_name = $1 AND u.user_host = $2
                AND c.text_channel_id IS NOT NULL
            UNION ALL
            SELECT NULL, d.id, NULL, d.text_channel_id
            FROM dm_channel_members u
            JOIN dm_channels d ON d.id = u.dm_channel_id
            WHERE u.user_name = $1 AND u.user_host = $2
        )
        SELECT c.server_id AS "server_id?", c.dm_channel_id AS "dm_channel_id?",
            c.channel_id AS "channel_id?",
            c.text_channel_id AS "text_channel_id!", m.id, m.created_at
        FROM channels c
        CROSS JOIN LATERAL (
            SELECT id, created_at
            FROM messages
            WHERE text_channel_id = c.text_channel_id AND created_at <= $3
            ORDER BY created_at DESC, id DESC
            LIMIT 1
        ) m
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        before,
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            Ok(OwnedReadPosition {
                owner: channels::owner(row.server_id, row.dm_channel_id)?,
                channel_id: row.channel_id.map(Into::into),
                thread_id: None,
                read_position: ReadPosition {
                    text_channel_ref: TextChannelRef::new(
                        host.clone(),
                        row.text_channel_id.into(),
                    ),
                    message: MessagePosition {
                        id: row.id.into(),
                        created_at: row.created_at,
                    },
                },
            })
        })
        .collect()
}

/// Hosts that a home user was in servers or DM channels of when this host
/// started keeping read positions, whose positions there haven't started
/// yet, with when it started.
pub async fn get_backfills(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
) -> ApiResult<Vec<(Host, OffsetDateTime)>> {
    let rows = sqlx::query!(
        r#"
        SELECT host AS "host: Host", created_at
        FROM read_position_backfills
        WHERE user_name = $1 AND user_host = $2
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.host, row.created_at))
        .collect())
}

/// Note that a home user's positions on `host` have started.
pub async fn delete_backfill(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
    host: &Host,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        DELETE FROM read_position_backfills
        WHERE user_name = $1 AND user_host = $2 AND host = $3
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        host.as_str(),
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// How writing a read position treats the one already there, if any.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PositionWrite {
    /// Moves a position forward, starting it unless its text channel is a
    /// thread's, which only joining does.
    Advance,
    /// Starts a position in a thread if there is none, joining it, but never
    /// moves one. Other text channels are left as they are.
    Join,
    /// Starts a position or moves it forward.
    JoinOrAdvance,
}

impl PositionWrite {
    /// Whether a position may start, and whether one may move.
    fn allows(self, position: &OwnedReadPosition) -> (bool, bool) {
        let in_thread = position.thread_id.is_some();
        match self {
            Self::Advance => (!in_thread, true),
            Self::Join => (in_thread, false),
            Self::JoinOrAdvance => (true, true),
        }
    }
}

/// Write a home user's read position in a text channel on this host at
/// `position`, which `locate` or `latest` found here, as `write` allows.
/// Returns the new position, or `None` if it didn't change.
pub async fn upsert_local(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
    position: &OwnedReadPosition,
    write: PositionWrite,
) -> ApiResult<Option<ReadPosition>> {
    let (server_id, dm_channel_id) = owner_ids(position.owner);
    let read_position = &position.read_position;
    let (start, advance) = write.allows(position);
    let result = if start {
        sqlx::query!(
            r#"
            INSERT INTO read_positions (
                user_name, user_host, text_channel_id, server_id,
                dm_channel_id, message_id, message_created_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT (user_name, user_host, text_channel_id) DO UPDATE
                SET message_id = EXCLUDED.message_id,
                    message_created_at = EXCLUDED.message_created_at
                WHERE $8 AND (
                    read_positions.message_created_at,
                    read_positions.message_id
                ) < (EXCLUDED.message_created_at, EXCLUDED.message_id)
            "#,
            user_ref.name,
            user_ref.host.as_str(),
            read_position.text_channel_ref.id.as_uuid(),
            server_id,
            dm_channel_id,
            read_position.message.id.as_uuid(),
            read_position.message.created_at,
            advance,
        )
        .execute(executor)
        .await
        .map_err(missing_membership)?
    } else if advance {
        // Only an update, so that a position that was just dropped, such as
        // by leaving a thread, stays dropped.
        sqlx::query!(
            r#"
                UPDATE read_positions
                SET message_id = $4, message_created_at = $5
                WHERE user_name = $1 AND user_host = $2
                    AND text_channel_id = $3
                    AND (message_created_at, message_id) < ($5, $4)
                "#,
            user_ref.name,
            user_ref.host.as_str(),
            read_position.text_channel_ref.id.as_uuid(),
            read_position.message.id.as_uuid(),
            read_position.message.created_at,
        )
        .execute(executor)
        .await?
    } else {
        return Ok(None);
    };
    Ok((result.rows_affected() > 0).then(|| read_position.clone()))
}

/// Write a home user's read position in a text channel on another host at
/// `position`, which that host gave, as `write` allows. Returns the new
/// position, or `None` if it didn't change.
pub async fn upsert_remote(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
    position: &OwnedReadPosition,
    write: PositionWrite,
) -> ApiResult<Option<ReadPosition>> {
    let (server_id, dm_channel_id) = owner_ids(position.owner);
    let read_position = &position.read_position;
    let (start, advance) = write.allows(position);
    let result = if start {
        sqlx::query!(
            r#"
            INSERT INTO remote_read_positions (
                user_name, user_host, text_channel_host, text_channel_id,
                server_id, channel_id, thread_id, dm_channel_id, message_id,
                message_created_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)
            ON CONFLICT (
                user_name, user_host, text_channel_host, text_channel_id
            ) DO UPDATE
                SET message_id = EXCLUDED.message_id,
                    message_created_at = EXCLUDED.message_created_at
                WHERE $11 AND (
                    remote_read_positions.message_created_at,
                    remote_read_positions.message_id
                ) < (EXCLUDED.message_created_at, EXCLUDED.message_id)
            "#,
            user_ref.name,
            user_ref.host.as_str(),
            read_position.text_channel_ref.host.as_str(),
            read_position.text_channel_ref.id.as_uuid(),
            server_id,
            position.channel_id.map(|id| id.as_uuid()),
            position.thread_id.map(|id| id.as_uuid()),
            dm_channel_id,
            read_position.message.id.as_uuid(),
            read_position.message.created_at,
            advance,
        )
        .execute(executor)
        .await
        .map_err(missing_membership)?
    } else if advance {
        // Only an update, as for local positions
        sqlx::query!(
            r#"
                UPDATE remote_read_positions
                SET message_id = $5, message_created_at = $6
                WHERE user_name = $1 AND user_host = $2
                    AND text_channel_host = $3 AND text_channel_id = $4
                    AND (message_created_at, message_id) < ($6, $5)
                "#,
            user_ref.name,
            user_ref.host.as_str(),
            read_position.text_channel_ref.host.as_str(),
            read_position.text_channel_ref.id.as_uuid(),
            read_position.message.id.as_uuid(),
            read_position.message.created_at,
        )
        .execute(executor)
        .await?
    } else {
        return Ok(None);
    };
    Ok((result.rows_affected() > 0).then(|| read_position.clone()))
}

fn owner_ids(owner: TextChannelOwner) -> (Option<Uuid>, Option<Uuid>) {
    match owner {
        TextChannelOwner::Server(server_id) => {
            (Some(server_id.as_uuid()), None)
        }
        TextChannelOwner::DmChannel(dm_channel_id) => {
            (None, Some(dm_channel_id.as_uuid()))
        }
    }
}

/// Positions need a membership of what owns their text channel, which may
/// have just gone, or which this host never cached.
fn missing_membership(error: sqlx::Error) -> ApiError {
    match &error {
        sqlx::Error::Database(db_error)
            if db_error.is_foreign_key_violation() =>
        {
            ApiError::NotFound
        }
        _ => error.into(),
    }
}

/// A home user's read position in a text channel, on this host or another.
pub async fn get(
    executor: impl PgExecutor<'_>,
    local_host: &Host,
    user_ref: &UserRef,
    text_channel_ref: &TextChannelRef,
) -> ApiResult<Option<ReadPosition>> {
    let host = (text_channel_ref.host != *local_host)
        .then_some(text_channel_ref.host.as_str());
    let message = sqlx::query!(
        r#"
        SELECT message_id AS "message_id!",
            message_created_at AS "message_created_at!"
        FROM read_positions
        WHERE user_name = $1 AND user_host = $2 AND text_channel_id = $4
            AND $3::TEXT IS NULL
        UNION ALL
        SELECT message_id, message_created_at
        FROM remote_read_positions
        WHERE user_name = $1 AND user_host = $2 AND text_channel_host = $3
            AND text_channel_id = $4
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        host,
        text_channel_ref.id.as_uuid(),
    )
    .fetch_optional(executor)
    .await?;
    Ok(message.map(|row| ReadPosition {
        text_channel_ref: text_channel_ref.clone(),
        message: MessagePosition {
            id: row.message_id.into(),
            created_at: row.message_created_at,
        },
    }))
}

/// All of a home user's read positions, on this host and others.
pub async fn get_by_user(
    executor: impl PgExecutor<'_>,
    local_host: &Host,
    user_ref: &UserRef,
) -> ApiResult<Vec<ReadPosition>> {
    let rows = sqlx::query!(
        r#"
        SELECT NULL::TEXT AS "host?: Host",
            text_channel_id AS "text_channel_id!",
            message_id AS "message_id!",
            message_created_at AS "message_created_at!"
        FROM read_positions
        WHERE user_name = $1 AND user_host = $2
        UNION ALL
        SELECT text_channel_host, text_channel_id, message_id,
            message_created_at
        FROM remote_read_positions
        WHERE user_name = $1 AND user_host = $2
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| ReadPosition {
            text_channel_ref: TextChannelRef::new(
                row.host.unwrap_or_else(|| local_host.clone()),
                row.text_channel_id.into(),
            ),
            message: MessagePosition {
                id: row.message_id.into(),
                created_at: row.message_created_at,
            },
        })
        .collect())
}

/// Summaries of a user's read positions in the text channels of the servers
/// and DM channels on this host that they are in, or only in
/// `text_channel_id`. `read_positions` gives their positions, which their
/// home host keeps, and those in other text channels are ignored. Threads are
/// only summarized where the user has a position, since that is their
/// membership.
pub async fn get_summaries(
    executor: impl PgExecutor<'_>,
    host: &Host,
    user_ref: &UserRef,
    read_positions: &[ReadPosition],
    text_channel_id: Option<TextChannelId>,
) -> ApiResult<Vec<ReadPositionSummary>> {
    let (channel_ids, (message_ids, message_times)): (
        Vec<Uuid>,
        (Vec<Uuid>, Vec<OffsetDateTime>),
    ) = read_positions
        .iter()
        .filter(|position| position.text_channel_ref.host == *host)
        .map(|position| {
            (
                position.text_channel_ref.id.as_uuid(),
                (position.message.id.as_uuid(), position.message.created_at),
            )
        })
        .unzip();
    let rows = sqlx::query!(
        r#"
        WITH channels AS (
            SELECT c.text_channel_id AS id
            FROM server_users u
            JOIN server_channels c ON c.server_id = u.server_id
            WHERE u.user_name = $1 AND u.user_host = $2
                AND c.text_channel_id IS NOT NULL
            UNION ALL
            SELECT t.text_channel_id
            FROM server_users u
            JOIN server_threads t ON t.server_id = u.server_id
            WHERE u.user_name = $1 AND u.user_host = $2
                AND t.text_channel_id = ANY($3)
            UNION ALL
            SELECT d.text_channel_id
            FROM dm_channel_members u
            JOIN dm_channels d ON d.id = u.dm_channel_id
            WHERE u.user_name = $1 AND u.user_host = $2
        )
        SELECT c.id AS "text_channel_id!",
            p.message_id AS "read_message_id?",
            p.message_created_at AS "read_message_created_at?",
            latest.id AS "latest_message_id?",
            latest.created_at AS "latest_message_created_at?",
            (
                SELECT count(*)
                FROM (
                    SELECT 1
                    FROM messages m
                    WHERE m.text_channel_id = c.id AND m.deleted_at IS NULL
                        AND (m.author_name, m.author_host)
                            IS DISTINCT FROM ($1, $2)
                        -- Without a position, every message is unread. One
                        -- bound either way lets the index find the range.
                        AND (m.created_at, m.id) > (
                            COALESCE(p.message_created_at, '-infinity'),
                            COALESCE(p.message_id, '00000000-0000-0000-0000-000000000000')
                        )
                    LIMIT $6
                ) unread
            ) AS "unread_count!"
        FROM channels c
        LEFT JOIN UNNEST($3::UUID[], $4::UUID[], $5::TIMESTAMPTZ[])
            AS p (text_channel_id, message_id, message_created_at)
            ON p.text_channel_id = c.id
        LEFT JOIN LATERAL (
            SELECT id, created_at
            FROM messages
            WHERE text_channel_id = c.id
            ORDER BY created_at DESC, id DESC
            LIMIT 1
        ) latest ON TRUE
        WHERE $7::UUID IS NULL OR c.id = $7
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        &channel_ids,
        &message_ids,
        &message_times,
        i64::from(UNREAD_COUNT_LIMIT),
        text_channel_id.map(|id| id.as_uuid()),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| ReadPositionSummary {
            text_channel_ref: TextChannelRef::new(
                host.clone(),
                row.text_channel_id.into(),
            ),
            read_message: position(
                row.read_message_id,
                row.read_message_created_at,
            ),
            latest_message: position(
                row.latest_message_id,
                row.latest_message_created_at,
            ),
            unread_count: u32::try_from(row.unread_count)
                .unwrap_or(UNREAD_COUNT_LIMIT),
        })
        .collect())
}

fn position(
    id: Option<Uuid>,
    created_at: Option<OffsetDateTime>,
) -> Option<MessagePosition> {
    Some(MessagePosition {
        id: id?.into(),
        created_at: created_at?,
    })
}

/// Drop a home user's read position in a thread, on this host or another,
/// which leaves it. Returns the thread's text channel, if there was one.
pub async fn delete_by_thread(
    executor: impl PgExecutor<'_>,
    local_host: &Host,
    user_ref: &UserRef,
    thread_ref: &ServerThreadRef,
) -> ApiResult<Option<TextChannelRef>> {
    let text_channel_id = if thread_ref.host == *local_host {
        sqlx::query_scalar!(
            r#"
            DELETE FROM read_positions rp
            USING server_threads t
            WHERE t.id = $3 AND rp.text_channel_id = t.text_channel_id
                AND rp.user_name = $1 AND rp.user_host = $2
            RETURNING rp.text_channel_id AS "text_channel_id: TextChannelId"
            "#,
            user_ref.name,
            user_ref.host.as_str(),
            thread_ref.id.as_uuid(),
        )
        .fetch_optional(executor)
        .await?
    } else {
        sqlx::query_scalar!(
            r#"
            DELETE FROM remote_read_positions
            WHERE user_name = $1 AND user_host = $2 AND text_channel_host = $3
                AND thread_id = $4
            RETURNING text_channel_id AS "text_channel_id: TextChannelId"
            "#,
            user_ref.name,
            user_ref.host.as_str(),
            thread_ref.host.as_str(),
            thread_ref.id.as_uuid(),
        )
        .fetch_optional(executor)
        .await?
    };
    Ok(text_channel_id
        .map(|id| TextChannelRef::new(thread_ref.host.clone(), id)))
}

/// Drop home users' read positions in a deleted thread on another host.
pub async fn delete_remote_by_thread(
    executor: impl PgExecutor<'_>,
    server_ref: &ServerRef,
    thread_id: ServerThreadId,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        DELETE FROM remote_read_positions
        WHERE text_channel_host = $1 AND server_id = $2 AND thread_id = $3
        "#,
        server_ref.host.as_str(),
        server_ref.id.as_uuid(),
        thread_id.as_uuid(),
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Drop home users' read positions in a deleted server channel on another
/// host, with those in its threads.
pub async fn delete_remote_by_channel(
    executor: impl PgExecutor<'_>,
    server_ref: &ServerRef,
    channel_id: ServerChannelId,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        DELETE FROM remote_read_positions
        WHERE text_channel_host = $1 AND server_id = $2 AND channel_id = $3
        "#,
        server_ref.host.as_str(),
        server_ref.id.as_uuid(),
        channel_id.as_uuid(),
    )
    .execute(executor)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;

    // Use one connection and roll back every test mutation, as the message
    // query tests do.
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

    /// A message in `channel` from `author`, `seconds` into 2026.
    async fn message(
        pool: &PgPool,
        channel: Uuid,
        author: &UserRef,
        seconds: i32,
        deleted: bool,
    ) -> MessageId {
        let id: Uuid = sqlx::query_scalar(
            "INSERT INTO messages (text_channel_id, author_name, author_host, body, deleted_at, created_at)
            VALUES ($1, $2, $3, CASE WHEN $4 THEN NULL ELSE 'text' END,
                CASE WHEN $4 THEN NOW() END,
                TIMESTAMPTZ '2026-01-01' + make_interval(secs => $5))
            RETURNING id",
        )
        .bind(channel)
        .bind(&author.name)
        .bind(author.host.as_str())
        .bind(deleted)
        .bind(f64::from(seconds))
        .fetch_one(pool)
        .await
        .unwrap();
        id.into()
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn positions_move_forward_and_leave_with_their_membership() {
        let pool = test_pool().await;
        let host = &Host::parse("localhost").unwrap();
        let [reader, other] =
            ["read-positions-test-reader", "read-positions-test-other"]
                .map(|name| UserRef::new(name.into(), host.clone()));
        for user in [&reader, &other] {
            sqlx::query(
                "INSERT INTO users (name, host, role) VALUES ($1, $2, 'user')",
            )
            .bind(&user.name)
            .bind(user.host.as_str())
            .execute(&pool)
            .await
            .unwrap();
        }
        let server: Uuid = sqlx::query_scalar(
            "INSERT INTO servers (title) VALUES ('test') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO server_users (server_id, user_name, user_host, role) VALUES ($1, $2, $3, 'member')")
            .bind(server)
            .bind(&reader.name)
            .bind(reader.host.as_str())
            .execute(&pool)
            .await
            .unwrap();
        let mut channels = Vec::new();
        for position in 0..2 {
            let channel: Uuid = sqlx::query_scalar(
                "INSERT INTO text_channels DEFAULT VALUES RETURNING id",
            )
            .fetch_one(&pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO server_channels (server_id, title, kind, text_channel_id, position) VALUES ($1, 'test', 'text', $2, $3)")
                .bind(server)
                .bind(channel)
                .bind(position)
                .execute(&pool)
                .await
                .unwrap();
            channels.push(channel);
        }
        let read = channels[0];
        let first = message(&pool, read, &other, 0, false).await;
        let second = message(&pool, read, &other, 1, false).await;
        // Neither the reader's own messages nor deleted ones are unread.
        message(&pool, read, &reader, 2, false).await;
        message(&pool, read, &other, 3, true).await;
        let last = message(&pool, read, &other, 4, false).await;

        // Starting at each channel's latest message leaves out empty ones.
        let latest =
            latest(&pool, host, TextChannelOwner::Server(server.into()))
                .await
                .unwrap();
        assert_eq!(latest.len(), 1);
        assert_eq!(latest[0].read_position.message.id, last);
        // A member's latest messages can stop at a time, one second into 2026.
        let before =
            OffsetDateTime::from_unix_timestamp(1_767_225_601).unwrap();
        let as_of = latest_by_member(&pool, host, &reader, before)
            .await
            .unwrap();
        assert_eq!(as_of.len(), 1);
        assert!(as_of[0].is_consistent());
        assert_eq!(as_of[0].read_position.message.id, second);

        let at_second = locate(&pool, host, second).await.unwrap();
        assert!(at_second.is_consistent());
        assert!(
            upsert_local(&pool, &reader, &at_second, PositionWrite::Advance)
                .await
                .unwrap()
                .is_some()
        );
        // An earlier message leaves the position where it is.
        let at_first = locate(&pool, host, first).await.unwrap();
        assert_eq!(
            upsert_local(&pool, &reader, &at_first, PositionWrite::Advance)
                .await
                .unwrap(),
            None
        );
        let text_channel_ref = &at_second.read_position.text_channel_ref;
        assert_eq!(
            get(&pool, host, &reader, text_channel_ref).await.unwrap(),
            Some(at_second.read_position.clone())
        );
        // Others need a membership. The violation aborts the transaction
        // up to the savepoint.
        sqlx::query("SAVEPOINT membership")
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            upsert_local(&pool, &other, &at_second, PositionWrite::Advance)
                .await,
            Err(ApiError::NotFound)
        ));
        sqlx::query("ROLLBACK TO SAVEPOINT membership")
            .execute(&pool)
            .await
            .unwrap();

        let positions = get_by_user(&pool, host, &reader).await.unwrap();
        let mut summaries =
            get_summaries(&pool, host, &reader, &positions, None)
                .await
                .unwrap();
        summaries
            .sort_by_key(|summary| summary.text_channel_ref.id != read.into());
        assert_eq!(summaries.len(), 2);
        assert_eq!(
            summaries[0].read_message,
            Some(at_second.read_position.message)
        );
        assert_eq!(
            summaries[0].latest_message.map(|message| message.id),
            Some(last)
        );
        assert_eq!(summaries[0].unread_count, 1);
        assert_eq!(summaries[1].read_message, None);
        assert_eq!(summaries[1].latest_message, None);
        assert_eq!(summaries[1].unread_count, 0);

        // Counts stop at the limit.
        sqlx::query("INSERT INTO messages (text_channel_id, author_name, author_host, body) SELECT $1, $2, $3, 'text' FROM generate_series(1, $4)")
            .bind(channels[1])
            .bind(&other.name)
            .bind(other.host.as_str())
            .bind(UNREAD_COUNT_LIMIT as i32 + 1)
            .execute(&pool)
            .await
            .unwrap();
        let unread = get_summaries(
            &pool,
            host,
            &reader,
            &positions,
            Some(channels[1].into()),
        )
        .await
        .unwrap();
        assert_eq!(unread.len(), 1);
        assert_eq!(unread[0].unread_count, UNREAD_COUNT_LIMIT);

        sqlx::query("DELETE FROM server_users WHERE server_id = $1")
            .bind(server)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(get_by_user(&pool, host, &reader).await.unwrap(), vec![]);
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn only_joining_starts_a_position_in_a_thread() {
        let pool = test_pool().await;
        let host = &Host::parse("localhost").unwrap();
        let [reader, other] =
            ["read-positions-test-reader", "read-positions-test-other"]
                .map(|name| UserRef::new(name.into(), host.clone()));
        for user in [&reader, &other] {
            sqlx::query(
                "INSERT INTO users (name, host, role) VALUES ($1, $2, 'user')",
            )
            .bind(&user.name)
            .bind(user.host.as_str())
            .execute(&pool)
            .await
            .unwrap();
        }
        let server: Uuid = sqlx::query_scalar(
            "INSERT INTO servers (title) VALUES ('test') RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO server_users (server_id, user_name, user_host, role) VALUES ($1, $2, $3, 'member')")
            .bind(server)
            .bind(&reader.name)
            .bind(reader.host.as_str())
            .execute(&pool)
            .await
            .unwrap();
        // The parent channel's text channel, then the thread's.
        let mut text_channels = Vec::new();
        for _ in 0..2 {
            text_channels.push(
                sqlx::query_scalar::<_, Uuid>(
                    "INSERT INTO text_channels DEFAULT VALUES RETURNING id",
                )
                .fetch_one(&pool)
                .await
                .unwrap(),
            );
        }
        let parent: Uuid = sqlx::query_scalar("INSERT INTO server_channels (server_id, title, kind, text_channel_id, position) VALUES ($1, 'test', 'text', $2, 0) RETURNING id")
            .bind(server)
            .bind(text_channels[0])
            .fetch_one(&pool)
            .await
            .unwrap();
        let thread: Uuid = sqlx::query_scalar("INSERT INTO server_threads (server_id, parent_channel_id, text_channel_id) VALUES ($1, $2, $3) RETURNING id")
            .bind(server)
            .bind(parent)
            .bind(text_channels[1])
            .fetch_one(&pool)
            .await
            .unwrap();
        message(&pool, text_channels[0], &other, 0, false).await;
        let first = message(&pool, text_channels[1], &other, 1, false).await;
        let second = message(&pool, text_channels[1], &other, 2, false).await;

        // Threads take no seeded positions.
        let latest =
            latest(&pool, host, TextChannelOwner::Server(server.into()))
                .await
                .unwrap();
        assert_eq!(latest.len(), 1);
        assert_eq!(
            latest[0].read_position.text_channel_ref.id,
            text_channels[0].into()
        );

        let at_first = locate(&pool, host, first).await.unwrap();
        assert!(at_first.is_consistent());
        assert_eq!(at_first.thread_id, Some(thread.into()));
        assert_eq!(at_first.channel_id, Some(parent.into()));
        // Reading a thread doesn't join it.
        assert_eq!(
            upsert_local(&pool, &reader, &at_first, PositionWrite::Advance)
                .await
                .unwrap(),
            None
        );
        let positions = get_by_user(&pool, host, &reader).await.unwrap();
        assert!(
            positions.iter().all(|position| position.text_channel_ref.id
                != text_channels[1].into())
        );
        let summaries = get_summaries(&pool, host, &reader, &positions, None)
            .await
            .unwrap();
        assert_eq!(summaries.len(), 1);

        // Joining starts a position, but never moves it.
        assert!(
            upsert_local(&pool, &reader, &at_first, PositionWrite::Join)
                .await
                .unwrap()
                .is_some()
        );
        let at_second = locate(&pool, host, second).await.unwrap();
        assert_eq!(
            upsert_local(&pool, &reader, &at_second, PositionWrite::Join)
                .await
                .unwrap(),
            None
        );
        let positions = get_by_user(&pool, host, &reader).await.unwrap();
        let summaries = get_summaries(&pool, host, &reader, &positions, None)
            .await
            .unwrap();
        assert_eq!(summaries.len(), 2);
        let in_thread = summaries
            .iter()
            .find(|summary| {
                summary.text_channel_ref.id == text_channels[1].into()
            })
            .unwrap();
        assert_eq!(in_thread.unread_count, 1);
        // Once joined, reading moves the position.
        assert!(
            upsert_local(&pool, &reader, &at_second, PositionWrite::Advance)
                .await
                .unwrap()
                .is_some()
        );

        // Leaving deletes the position, once, and reading doesn't start it
        // again.
        let thread_ref = ServerThreadRef::new(host.clone(), thread.into());
        assert_eq!(
            delete_by_thread(&pool, host, &reader, &thread_ref)
                .await
                .unwrap(),
            Some(at_second.read_position.text_channel_ref.clone())
        );
        assert_eq!(
            delete_by_thread(&pool, host, &reader, &thread_ref)
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            upsert_local(&pool, &reader, &at_second, PositionWrite::Advance)
                .await
                .unwrap(),
            None
        );
        // Joining only starts positions in threads.
        let in_parent = latest[0].clone();
        sqlx::query("DELETE FROM read_positions WHERE user_name = $1")
            .bind(&reader.name)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            upsert_local(&pool, &reader, &in_parent, PositionWrite::Join)
                .await
                .unwrap(),
            None
        );
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }
}
