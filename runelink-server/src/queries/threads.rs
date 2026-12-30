//! Threads beneath server channels, each owning a text channel.

use runelink_types::{
    channel::{ServerChannelId, TextChannelId},
    host::Host,
    message::{MessageId, MessageReplyPreview, NewMessage},
    profile::Profile,
    read_position::{MessagePosition, ReadPosition},
    server::ServerId,
    thread::{
        NewServerThread, ServerThread, ServerThreadId, ServerThreadPage,
        ServerThreadPageCursor, ServerThreadPageQuery, ServerThreadSort,
        ServerThreadUpdate, SortDirection,
    },
    user::{User, UserRef},
};
use sqlx::{PgConnection, PgExecutor, types::Json};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{messages::content, read_positions::message_parts};
use crate::error::{ApiError, ApiResult};

// Nullable database columns are confined to this boundary.
struct ThreadRow {
    id: Uuid,
    server_id: Uuid,
    parent_channel_id: Uuid,
    text_channel_id: Uuid,
    starter_message_id: Option<Uuid>,
    starter_created_at: Option<OffsetDateTime>,
    title: Option<String>,
    metadata: Option<serde_json::Value>,
    archived_at: Option<OffsetDateTime>,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
    latest_message_at: Option<OffsetDateTime>,
    creator: Option<Json<User>>,
    starter_author: Option<Json<User>>,
    starter_profile: Option<Json<Profile>>,
    starter_body: Option<String>,
    starter_deleted_at: Option<OffsetDateTime>,
    message_count: i64,
    latest_message_id: Option<Uuid>,
    latest_message_created_at: Option<OffsetDateTime>,
}

impl ThreadRow {
    fn into_thread(self, host: &Host) -> ApiResult<ServerThread> {
        let starter_preview = match (self.starter_body, self.starter_deleted_at)
        {
            (None, None) => None,
            (body, deleted_at) => Some(MessageReplyPreview {
                author: self.starter_author.map(|json_user| json_user.0),
                profile: self.starter_profile.map(|profile| profile.0),
                content: content(body, deleted_at)?,
            }),
        };
        let latest_message =
            match (self.latest_message_id, self.latest_message_created_at) {
                (Some(id), Some(created_at)) => Some(MessagePosition {
                    id: id.into(),
                    created_at,
                }),
                _ => None,
            };
        Ok(ServerThread {
            id: self.id.into(),
            host: host.clone(),
            server_id: self.server_id.into(),
            parent_channel_id: self.parent_channel_id.into(),
            text_channel_id: self.text_channel_id.into(),
            starter_message_id: self.starter_message_id.map(Into::into),
            starter_created_at: self.starter_created_at,
            starter_preview,
            title: self.title,
            creator: self.creator.map(|json_user| json_user.0),
            metadata: match self.metadata {
                None => None,
                Some(serde_json::Value::Object(metadata)) => Some(metadata),
                _ => {
                    return Err(ApiError::Internal(
                        "Invalid thread metadata".into(),
                    ));
                }
            },
            archived_at: self.archived_at,
            message_count: u32::try_from(self.message_count)
                .unwrap_or(u32::MAX),
            latest_message,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

/// Query [`ThreadRow`]s from threads `t` with their creators, starter
/// messages, and message counts. `$suffix` comes after the joins, and is a
/// string literal, so the query is still checked.
macro_rules! query_threads {
    ($suffix:tt $(, $arg:expr)* $(,)?) => {
        sqlx::query_as!(
            ThreadRow,
            r#"
            SELECT
                t.id AS "id!",
                t.server_id AS "server_id!",
                t.parent_channel_id AS "parent_channel_id!",
                t.text_channel_id AS "text_channel_id!",
                t.starter_message_id,
                t.title,
                t.metadata,
                t.archived_at,
                t.created_at AS "created_at!",
                t.updated_at AS "updated_at!",
                t.latest_message_at,
                to_jsonb(c) - 'bio' AS "creator: Json<User>",
                to_jsonb(sa) - 'bio' AS "starter_author: Json<User>",
                to_jsonb(sp) - 'bio' AS "starter_profile: Json<Profile>",
                s.created_at AS "starter_created_at?",
                s.body AS "starter_body?",
                s.deleted_at AS "starter_deleted_at?",
                (
                    SELECT count(*)
                    FROM messages m
                    WHERE m.text_channel_id = t.text_channel_id
                        AND m.deleted_at IS NULL
                ) AS "message_count!",
                latest.id AS "latest_message_id?",
                latest.created_at AS "latest_message_created_at?"
            FROM server_threads t
            LEFT JOIN users c
                ON c.name = t.creator_name AND c.host = t.creator_host
            LEFT JOIN messages s ON s.id = t.starter_message_id
            LEFT JOIN users sa
                ON sa.name = s.author_name AND sa.host = s.author_host
            LEFT JOIN profiles sp ON sp.id = s.profile_id
            LEFT JOIN LATERAL (
                SELECT id, created_at
                FROM messages
                WHERE text_channel_id = t.text_channel_id
                ORDER BY created_at DESC, id DESC
                LIMIT 1
            ) latest ON TRUE
            "# + $suffix
            $(, $arg)*
        )
    };
}

/// A title must have text, if it is given.
fn check_title(title: Option<&String>) -> ApiResult<()> {
    if title.is_some_and(|title| title.trim().is_empty()) {
        return Err(ApiError::BadRequest("Title cannot be empty".into()));
    }
    Ok(())
}

/// Insert a thread, along with the text channel it owns, returning both
/// IDs. A starter message that already started a thread is a conflict.
pub async fn insert(
    conn: &mut PgConnection,
    server_id: ServerId,
    parent_channel_id: ServerChannelId,
    new_thread: &NewServerThread,
    creator: &UserRef,
) -> ApiResult<(ServerThreadId, TextChannelId)> {
    check_title(new_thread.title.as_ref())?;
    if let Some(metadata) = &new_thread.metadata {
        runelink_types::metadata::validate_metadata(metadata)
            .map_err(ApiError::BadRequest)?;
    }
    let text_channel_id = sqlx::query_scalar!(
        "INSERT INTO text_channels DEFAULT VALUES RETURNING id;"
    )
    .fetch_one(&mut *conn)
    .await?;
    let id = sqlx::query_scalar!(
        r#"
        INSERT INTO server_threads (
            server_id, parent_channel_id, text_channel_id, starter_message_id,
            title, creator_name, creator_host, metadata
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        RETURNING id;
        "#,
        server_id.as_uuid(),
        parent_channel_id.as_uuid(),
        text_channel_id,
        new_thread.starter_message_id.map(|id| id.as_uuid()),
        new_thread.title,
        creator.name,
        creator.host.as_str(),
        new_thread.metadata.as_ref().map(Json) as _,
    )
    .fetch_one(conn)
    .await
    .map_err(|error| match &error {
        sqlx::Error::Database(db_error) if db_error.is_unique_violation() => {
            ApiError::Conflict(
                "A thread already started from this message".into(),
            )
        }
        _ => error.into(),
    })?;
    Ok((id.into(), text_channel_id.into()))
}

pub async fn get_by_id(
    executor: impl PgExecutor<'_>,
    host: &Host,
    thread_id: ServerThreadId,
) -> ApiResult<ServerThread> {
    query_threads!("WHERE t.id = $1", thread_id.as_uuid())
        .fetch_one(executor)
        .await?
        .into_thread(host)
}

/// The threads in a server that aren't archived, latest activity first,
/// leaving out those in forums, which are listed by channel.
pub async fn list_active_by_servers(
    executor: impl PgExecutor<'_>,
    host: &Host,
    server_ids: &[ServerId],
) -> ApiResult<Vec<ServerThread>> {
    let server_ids = Vec::from_iter(server_ids.iter().map(ServerId::as_uuid));
    query_threads!(
        r#"
        JOIN server_channels p ON p.id = t.parent_channel_id
        WHERE t.server_id = ANY($1) AND t.archived_at IS NULL
            AND p.kind <> 'forum'
        ORDER BY COALESCE(latest.created_at, t.created_at) DESC, t.id DESC
        "#,
        &server_ids,
    )
    .fetch_all(executor)
    .await?
    .into_iter()
    .map(|row| row.into_thread(host))
    .collect()
}

/// The threads beneath a server channel that are unread to a user, by the same
/// rules as their read position summaries. `read_positions` gives their
/// positions and marks in the channel and its threads.
///
/// This starts from the messages after the positions, so read threads before
/// them cost nothing.
pub async fn get_unread_ids(
    executor: impl PgExecutor<'_>,
    channel_id: ServerChannelId,
    user_ref: &UserRef,
    read_positions: &[ReadPosition],
) -> ApiResult<Vec<ServerThreadId>> {
    let text_channel_ids = read_positions
        .iter()
        .map(|position| position.text_channel_ref.id.as_uuid())
        .collect::<Vec<_>>();
    let (message_ids, message_times): (Vec<_>, Vec<_>) =
        read_positions.iter().map(message_parts).unzip();
    let mark_ids = read_positions
        .iter()
        .flat_map(|position| position.marks.iter())
        .map(|mark| mark.id.as_uuid())
        .collect::<Vec<_>>();
    // Marks are in subqueries, which are hashed, as there can be many
    let ids = sqlx::query_scalar!(
        r#"
        WITH positions AS (
            SELECT text_channel_id,
                COALESCE(message_created_at, '-infinity') AS time,
                COALESCE(message_id, '00000000-0000-0000-0000-000000000000')
                    AS id
            FROM UNNEST($4::UUID[], $5::UUID[], $6::TIMESTAMPTZ[])
                AS p (text_channel_id, message_id, message_created_at)
        )
        SELECT t.id AS "id!"
        FROM server_channels c
        LEFT JOIN positions p ON p.text_channel_id = c.text_channel_id
        JOIN messages m ON m.text_channel_id = c.text_channel_id
            -- Without a position, every message is unread
            AND (m.created_at, m.id) > (
                COALESCE(p.time, '-infinity'),
                COALESCE(p.id, '00000000-0000-0000-0000-000000000000')
            )
        JOIN server_threads t ON t.starter_message_id = m.id
        WHERE c.id = $1 AND t.archived_at IS NULL AND m.deleted_at IS NULL
            AND (m.author_name, m.author_host) IS DISTINCT FROM ($2, $3)
            AND m.id NOT IN (SELECT UNNEST($7::UUID[]))
        UNION
        SELECT t.id
        FROM positions p
        JOIN server_threads t ON t.text_channel_id = p.text_channel_id
        WHERE t.parent_channel_id = $1 AND t.archived_at IS NULL
            AND EXISTS (
                SELECT FROM messages m
                WHERE m.text_channel_id = p.text_channel_id
                    AND (m.created_at, m.id) > (p.time, p.id)
                    AND m.deleted_at IS NULL
                    AND (m.author_name, m.author_host)
                        IS DISTINCT FROM ($2, $3)
                    AND m.id NOT IN (SELECT UNNEST($7::UUID[]))
            )
        "#,
        channel_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
        &text_channel_ids,
        &message_ids as &[Option<Uuid>],
        &message_times as &[Option<OffsetDateTime>],
        &mark_ids,
    )
    .fetch_all(executor)
    .await?;
    Ok(ids.into_iter().map(Into::into).collect())
}

/// A page of the threads beneath a server channel, of at most `limit`, as
/// `query` sorts and filters them. `joined` gives the text channels of the
/// threads the requesting user is in, which a filter by them needs, and
/// `unread_ids` the threads to list first.
pub async fn list_page(
    executor: impl PgExecutor<'_>,
    host: &Host,
    channel_id: ServerChannelId,
    query: &ServerThreadPageQuery,
    joined: &[TextChannelId],
    unread_ids: &[ServerThreadId],
    limit: u32,
) -> ApiResult<ServerThreadPage> {
    let cursor = query
        .cursor()
        .map_err(|error| ApiError::BadRequest(error.into()))?;
    let [title, creator] = [&query.title, &query.creator].map(|text| {
        text.as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
    });
    let joined = joined.iter().map(|id| id.as_uuid()).collect::<Vec<_>>();
    let unread_ids =
        unread_ids.iter().map(|id| id.as_uuid()).collect::<Vec<_>>();
    // One more than the limit tells whether another page follows
    let mut rows = query_threads!(
        r#"
        JOIN UNNEST(ARRAY(
            SELECT t.id
            FROM server_threads t
            LEFT JOIN users c
                ON c.name = t.creator_name AND c.host = t.creator_host
            LEFT JOIN messages s ON s.id = t.starter_message_id
            LEFT JOIN profiles sp ON sp.id = s.profile_id
            LEFT JOIN profiles cp
                ON cp.server_id = t.server_id
                    AND cp.user_name = t.creator_name
                    AND cp.user_host = t.creator_host
            CROSS JOIN LATERAL (
                -- A thread can start from someone else's message
                SELECT COALESCE(
                    CASE WHEN (s.author_name, s.author_host)
                        IS NOT DISTINCT FROM (t.creator_name, t.creator_host)
                        THEN sp.display_name
                    END,
                    cp.display_name,
                    c.display_name
                ) AS name
            ) shown
            CROSS JOIN LATERAL (
                SELECT CASE WHEN $2 THEN t.created_at
                    ELSE COALESCE(t.latest_message_at, t.created_at)
                END AS time, t.id IN (SELECT UNNEST($13::UUID[])) AS is_unread
            ) sort
            WHERE t.parent_channel_id = $1
                AND ($4::BOOL IS NULL OR (t.archived_at IS NOT NULL) = $4)
                AND (
                    $5::BOOL IS NULL
                    OR (t.text_channel_id IN (SELECT UNNEST($6::UUID[]))) = $5
                )
                AND (
                    $7::TEXT IS NULL
                    OR ($11 AND lower($7) IN (
                        lower(shown.name),
                        t.creator_name,
                        '@' || t.creator_host,
                        t.creator_name || '@' || t.creator_host
                    ))
                    OR (NOT $11 AND (
                        strpos(lower(shown.name), lower($7)) > 0
                        OR strpos(
                            CASE WHEN strpos($7, '@') > 0
                                THEN t.creator_name || '@' || t.creator_host
                                ELSE t.creator_name
                            END,
                            lower($7)
                        ) > 0
                    ))
                )
                AND ($12::TEXT IS NULL OR strpos(lower(t.title), lower($12)) > 0)
                AND (
                    $8::TIMESTAMPTZ IS NULL
                    OR sort.is_unread < $14
                    OR (sort.is_unread = $14 AND (
                        ($3 AND (sort.time, t.id) < ($8, $9))
                        OR (NOT $3 AND (sort.time, t.id) > ($8, $9))
                    ))
                )
            ORDER BY
                sort.is_unread DESC,
                CASE WHEN $3 THEN sort.time END DESC,
                CASE WHEN $3 THEN t.id END DESC,
                sort.time ASC, t.id ASC
            LIMIT $10
        )) WITH ORDINALITY AS page (id, position) ON page.id = t.id
        ORDER BY page.position
        "#,
        channel_id.as_uuid(),
        query.sort == ServerThreadSort::Created,
        query.direction == SortDirection::Descending,
        query.archived,
        query.joined,
        &joined,
        creator,
        cursor.map(|cursor| cursor.after_time),
        cursor.map(|cursor| cursor.after_id.as_uuid()),
        i64::from(limit) + 1,
        query.creator_exact,
        title,
        &unread_ids,
        cursor.is_some_and(|cursor| cursor.after_unread),
    )
    .fetch_all(executor)
    .await?;
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let next =
        rows.last()
            .filter(|_| has_more)
            .map(|row| ServerThreadPageCursor {
                after_time: match query.sort {
                    ServerThreadSort::Created => row.created_at,
                    ServerThreadSort::LatestActivity => {
                        row.latest_message_at.unwrap_or(row.created_at)
                    }
                },
                after_id: row.id.into(),
                after_unread: unread_ids.contains(&row.id),
            });
    let threads = rows
        .into_iter()
        .map(|row| row.into_thread(host))
        .collect::<ApiResult<Vec<_>>>()?;
    Ok(ServerThreadPage { threads, next })
}

/// What a thread's permissions depend on.
pub struct ThreadAccess {
    pub server_id: ServerId,
    pub creator: Option<UserRef>,
    /// Whether its parent is a forum.
    pub is_post: bool,
}

pub async fn get_access(
    executor: impl PgExecutor<'_>,
    thread_id: ServerThreadId,
) -> ApiResult<ThreadAccess> {
    let row = sqlx::query!(
        r#"
        SELECT t.server_id, t.creator_name,
            t.creator_host AS "creator_host: Host",
            p.kind = 'forum' AS "is_post!"
        FROM server_threads t
        JOIN server_channels p ON p.id = t.parent_channel_id
        WHERE t.id = $1
        "#,
        thread_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    let creator = match (row.creator_name, row.creator_host) {
        (Some(name), Some(host)) => Some(UserRef::new(name, host)),
        _ => None,
    };
    Ok(ThreadAccess {
        server_id: row.server_id.into(),
        creator,
        is_post: row.is_post,
    })
}

/// Change a thread's title, metadata, or archival, if it hasn't changed
/// since `expected_updated_at`.
pub async fn update(
    conn: &mut PgConnection,
    host: &Host,
    server_id: ServerId,
    thread_id: ServerThreadId,
    update: &ServerThreadUpdate,
) -> ApiResult<ServerThread> {
    check_title(update.title.as_ref().and_then(Option::as_ref))?;
    if let Some(Some(metadata)) = &update.metadata {
        runelink_types::metadata::validate_metadata(metadata)
            .map_err(ApiError::BadRequest)?;
    }
    let row = sqlx::query!(
        r#"
        SELECT title, metadata, archived_at, updated_at
        FROM server_threads
        WHERE id = $1 AND server_id = $2
        "#,
        thread_id.as_uuid(),
        server_id.as_uuid(),
    )
    .fetch_one(&mut *conn)
    .await?;
    if row.updated_at != update.expected_updated_at {
        return Err(ApiError::Conflict(
            "Resource changed. Reload it before saving.".into(),
        ));
    }
    let title = update.title.clone().unwrap_or(row.title.clone());
    let metadata = update
        .metadata
        .clone()
        .map(|metadata| metadata.map(serde_json::Value::Object))
        .unwrap_or(row.metadata.clone());
    let archived = update.archived.unwrap_or(row.archived_at.is_some());
    // Unchanged threads keep their version
    if title != row.title
        || metadata != row.metadata
        || archived != row.archived_at.is_some()
    {
        sqlx::query!(
            r#"
            UPDATE server_threads
            SET title = $2, metadata = $3,
                archived_at = CASE
                    WHEN NOT $4 THEN NULL
                    ELSE COALESCE(archived_at, NOW())
                END
            WHERE id = $1
            "#,
            thread_id.as_uuid(),
            title,
            metadata,
            archived,
        )
        .execute(&mut *conn)
        .await?;
    }
    get_by_id(conn, host, thread_id).await
}

/// The thread and first message that a creator already started from a
/// starter message, with the same idempotency key, if they did, so that a
/// retry gets them again. Only the first message of a thread they created
/// counts, so another message with the key isn't taken for it.
pub async fn find_retried(
    executor: impl PgExecutor<'_>,
    parent_channel_id: ServerChannelId,
    starter_message_id: MessageId,
    first_message: &NewMessage,
) -> ApiResult<Option<(ServerThreadId, MessageId)>> {
    let Some(key) = first_message.idempotency_key else {
        return Ok(None);
    };
    let row = sqlx::query!(
        r#"
        SELECT t.id AS thread_id, m.id AS message_id
        FROM messages m
        JOIN server_threads t ON t.text_channel_id = m.text_channel_id
        WHERE m.idempotency_key = $1
            AND m.author_name = $2 AND m.author_host = $3
            AND t.creator_name = $2 AND t.creator_host = $3
            AND t.parent_channel_id = $4 AND t.starter_message_id = $5
            AND NOT EXISTS (
                SELECT 1 FROM messages e
                WHERE e.text_channel_id = m.text_channel_id
                    AND (e.created_at, e.id) < (m.created_at, m.id)
            )
        "#,
        key.as_uuid(),
        first_message.author.name,
        first_message.author.host.as_str(),
        parent_channel_id.as_uuid(),
        starter_message_id.as_uuid(),
    )
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|row| (row.thread_id.into(), row.message_id.into())))
}

/// The post and starter message that a creator already started in a forum's
/// text channel with the same idempotency key, if they did, so that a retry
/// gets them again.
pub async fn find_retried_post(
    executor: impl PgExecutor<'_>,
    parent_text_channel_id: TextChannelId,
    starter_message: &NewMessage,
) -> ApiResult<Option<(ServerThreadId, MessageId)>> {
    let Some(key) = starter_message.idempotency_key else {
        return Ok(None);
    };
    let row = sqlx::query!(
        r#"
        SELECT t.id AS thread_id, m.id AS message_id
        FROM messages m
        JOIN server_threads t ON t.starter_message_id = m.id
        WHERE m.idempotency_key = $1
            AND m.author_name = $2 AND m.author_host = $3
            AND m.text_channel_id = $4
        "#,
        key.as_uuid(),
        starter_message.author.name,
        starter_message.author.host.as_str(),
        parent_text_channel_id.as_uuid(),
    )
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|row| (row.thread_id.into(), row.message_id.into())))
}

/// The forum's text channel and starter message of a thread that is a post,
/// unless the starter was deleted.
pub async fn get_post_starter(
    executor: impl PgExecutor<'_>,
    thread_id: ServerThreadId,
) -> ApiResult<Option<(TextChannelId, MessageId)>> {
    let row = sqlx::query!(
        r#"
        SELECT p.text_channel_id AS "text_channel_id!", m.id AS message_id
        FROM server_threads t
        JOIN server_channels p ON p.id = t.parent_channel_id
        JOIN messages m ON m.id = t.starter_message_id
        WHERE t.id = $1 AND p.kind = 'forum' AND m.deleted_at IS NULL
        "#,
        thread_id.as_uuid(),
    )
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|row| (row.text_channel_id.into(), row.message_id.into())))
}

/// Delete a thread, returning its parent and the text channel it owned. The
/// text channel and its messages are deleted by a database trigger.
pub async fn delete(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    thread_id: ServerThreadId,
) -> ApiResult<(ServerChannelId, TextChannelId)> {
    let row = sqlx::query!(
        r#"
        DELETE FROM server_threads WHERE id = $1 AND server_id = $2
        RETURNING parent_channel_id, text_channel_id;
        "#,
        thread_id.as_uuid(),
        server_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    Ok((row.parent_channel_id.into(), row.text_channel_id.into()))
}

/// The text channels of the threads beneath a server channel.
pub async fn get_text_channel_ids_by_channel(
    executor: impl PgExecutor<'_>,
    channel_id: ServerChannelId,
) -> ApiResult<Vec<TextChannelId>> {
    let ids = sqlx::query_scalar!(
        "SELECT text_channel_id FROM server_threads WHERE parent_channel_id = $1;",
        channel_id.as_uuid(),
    )
    .fetch_all(executor)
    .await?;
    Ok(ids.into_iter().map(Into::into).collect())
}

/// The text channels of a server's archived threads.
pub async fn get_archived_text_channel_ids(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
) -> ApiResult<Vec<TextChannelId>> {
    let ids = sqlx::query_scalar!(
        r#"
        SELECT text_channel_id FROM server_threads
        WHERE server_id = $1 AND archived_at IS NOT NULL;
        "#,
        server_id.as_uuid(),
    )
    .fetch_all(executor)
    .await?;
    Ok(ids.into_iter().map(Into::into).collect())
}

/// Reopen the thread that owns a text channel if it is archived, returning
/// its ID if it was.
pub async fn reopen(
    executor: impl PgExecutor<'_>,
    text_channel_id: TextChannelId,
) -> ApiResult<Option<ServerThreadId>> {
    let id = sqlx::query_scalar!(
        r#"
        UPDATE server_threads SET archived_at = NULL
        WHERE text_channel_id = $1 AND archived_at IS NOT NULL
        RETURNING id;
        "#,
        text_channel_id.as_uuid(),
    )
    .fetch_optional(executor)
    .await?;
    Ok(id.map(Into::into))
}

/// Whether a message can start a thread in a text channel: it is there and
/// isn't deleted.
pub async fn check_starter(
    executor: impl PgExecutor<'_>,
    text_channel_id: TextChannelId,
    message_id: MessageId,
) -> ApiResult<()> {
    let found = sqlx::query_scalar!(
        r#"
        SELECT EXISTS (
            SELECT 1 FROM messages
            WHERE id = $1 AND text_channel_id = $2 AND deleted_at IS NULL
        ) AS "exists!"
        "#,
        message_id.as_uuid(),
        text_channel_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    if !found {
        return Err(ApiError::BadRequest(
            "Starter message not found in the parent channel".into(),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use runelink_types::{channel::ServerChannelRef, message::MessageContent};
    use sqlx::PgPool;

    use super::*;
    use crate::queries::{
        messages,
        read_positions::{PositionScope, get_by_user, get_summaries},
    };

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

    async fn message(
        pool: &PgPool,
        text_channel: Uuid,
        author: &UserRef,
        deleted: bool,
    ) -> Uuid {
        let message = messages::insert(
            &mut pool.acquire().await.unwrap(),
            &author.host,
            MessageId::new(),
            text_channel.into(),
            &NewMessage {
                author: author.clone(),
                body: "text".into(),
                reply_to: None,
                metadata: None,
                idempotency_key: None,
                attachments: Vec::new(),
                profile_id: None,
                displayed_created_at: None,
            },
            crate::db::now(),
        )
        .await
        .unwrap();
        if deleted {
            sqlx::query(
                "UPDATE messages SET body = NULL, deleted_at = now()
                WHERE id = $1",
            )
            .bind(message.id)
            .execute(pool)
            .await
            .unwrap();
        }
        message.id.as_uuid()
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn threads_count_their_messages_and_leave_with_their_parent() {
        let pool = test_pool().await;
        let host = &Host::parse("localhost").unwrap();
        let author = UserRef::new("threads-test-author".into(), host.clone());
        sqlx::query(
            "INSERT INTO users (name, host, role) VALUES ($1, $2, 'user')",
        )
        .bind(&author.name)
        .bind(author.host.as_str())
        .execute(&pool)
        .await
        .unwrap();
        let server: Uuid = sqlx::query_scalar(
            "INSERT INTO servers (title, visibility, discoverable)
            VALUES ('test', 'public', TRUE) RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let parent_text_channel: Uuid = sqlx::query_scalar(
            "INSERT INTO text_channels DEFAULT VALUES RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let parent: Uuid = sqlx::query_scalar("INSERT INTO server_channels (server_id, title, kind, text_channel_id, position) VALUES ($1, 'test', 'text', $2, 0) RETURNING id")
            .bind(server)
            .bind(parent_text_channel)
            .fetch_one(&pool)
            .await
            .unwrap();
        let starter = message(&pool, parent_text_channel, &author, false).await;
        let mut conn = pool.acquire().await.unwrap();
        let new_thread = NewServerThread {
            starter_message_id: Some(starter.into()),
            starter_message: None,
            title: None,
            metadata: None,
            first_message: None,
        };
        let (thread_id, text_channel_id) = insert(
            &mut conn,
            server.into(),
            parent.into(),
            &new_thread,
            &author,
        )
        .await
        .unwrap();
        // A message starts only one thread.
        sqlx::query("SAVEPOINT duplicate")
            .execute(&mut *conn)
            .await
            .unwrap();
        assert!(matches!(
            insert(
                &mut conn,
                server.into(),
                parent.into(),
                &new_thread,
                &author
            )
            .await,
            Err(ApiError::Conflict(_))
        ));
        sqlx::query("ROLLBACK TO SAVEPOINT duplicate")
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);

        let thread = get_by_id(&pool, host, thread_id).await.unwrap();
        assert_eq!(thread.text_channel_id, text_channel_id);
        assert_eq!(thread.creator.unwrap().name, author.name);
        assert!(matches!(
            thread.starter_preview.unwrap().content,
            MessageContent::Active { .. }
        ));
        assert_eq!((thread.message_count, thread.latest_message), (0, None));

        // Deleted messages don't count, but are the latest.
        let first =
            message(&pool, text_channel_id.as_uuid(), &author, false).await;
        let deleted =
            message(&pool, text_channel_id.as_uuid(), &author, true).await;
        let thread = get_by_id(&pool, host, thread_id).await.unwrap();
        assert_eq!(thread.message_count, 1);
        assert_eq!(thread.latest_message.unwrap().id, deleted.into());

        // A retry of the first message, by its key, finds the thread.
        let key = runelink_types::message::MessageIdempotencyKey::new();
        sqlx::query("UPDATE messages SET idempotency_key = $1 WHERE id = $2")
            .bind(key.as_uuid())
            .bind(first)
            .execute(&pool)
            .await
            .unwrap();
        let retry = NewMessage {
            author: author.clone(),
            body: "text".into(),
            reply_to: None,
            metadata: None,
            attachments: Vec::new(),
            idempotency_key: Some(key),
            profile_id: None,
            displayed_created_at: None,
        };
        assert_eq!(
            find_retried(&pool, parent.into(), starter.into(), &retry)
                .await
                .unwrap(),
            Some((thread_id, first.into()))
        );
        assert_eq!(
            find_retried(&pool, parent.into(), MessageId::new(), &retry)
                .await
                .unwrap(),
            None
        );
        // Nor does another user's first message, since they didn't create it.
        let other = UserRef::new("threads-test-other".into(), host.clone());
        sqlx::query(
            "INSERT INTO users (name, host, role) VALUES ($1, $2, 'user')",
        )
        .bind(&other.name)
        .bind(other.host.as_str())
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE messages SET author_name = $1 WHERE id = $2")
            .bind(&other.name)
            .bind(first)
            .execute(&pool)
            .await
            .unwrap();
        let by_other = NewMessage {
            author: other.clone(),
            ..retry.clone()
        };
        assert_eq!(
            find_retried(&pool, parent.into(), starter.into(), &by_other)
                .await
                .unwrap(),
            None
        );
        sqlx::query("UPDATE messages SET author_name = $1 WHERE id = $2")
            .bind(&author.name)
            .bind(first)
            .execute(&pool)
            .await
            .unwrap();
        // A later message's key doesn't, since it didn't start the thread.
        let later_key = runelink_types::message::MessageIdempotencyKey::new();
        sqlx::query("UPDATE messages SET idempotency_key = $1 WHERE id = $2")
            .bind(later_key.as_uuid())
            .bind(deleted)
            .execute(&pool)
            .await
            .unwrap();
        let later = NewMessage {
            attachments: Vec::new(),
            idempotency_key: Some(later_key),
            ..retry.clone()
        };
        assert_eq!(
            find_retried(&pool, parent.into(), starter.into(), &later)
                .await
                .unwrap(),
            None
        );

        // Archived threads leave the active list, but not their channel's.
        let mut conn = pool.acquire().await.unwrap();
        let archived = update(
            &mut conn,
            host,
            server.into(),
            thread_id,
            &ServerThreadUpdate {
                expected_updated_at: thread.updated_at,
                title: Some(Some("Title".into())),
                metadata: None,
                archived: Some(true),
            },
        )
        .await
        .unwrap();
        drop(conn);
        assert!(archived.is_archived());
        assert_eq!(archived.title.as_deref(), Some("Title"));
        assert!(
            list_active_by_servers(&pool, host, &[server.into()])
                .await
                .unwrap()
                .is_empty()
        );
        let page = list_page(
            &pool,
            host,
            parent.into(),
            &ServerThreadPageQuery::default(),
            &[],
            &[],
            10,
        )
        .await
        .unwrap();
        assert_eq!(page.threads.len(), 1);
        assert_eq!(
            get_archived_text_channel_ids(&pool, server.into())
                .await
                .unwrap(),
            vec![text_channel_id]
        );

        // Reopening it for a new message works once.
        assert_eq!(
            reopen(&pool, text_channel_id).await.unwrap(),
            Some(thread_id)
        );
        assert_eq!(reopen(&pool, text_channel_id).await.unwrap(), None);
        assert!(
            !get_by_id(&pool, host, thread_id)
                .await
                .unwrap()
                .is_archived()
        );

        // Deleting the parent deletes the thread and its text channel.
        sqlx::query("DELETE FROM server_channels WHERE id = $1")
            .bind(parent)
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            get_by_id(&pool, host, thread_id).await,
            Err(ApiError::NotFound)
        ));
        let text_channel_left: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM text_channels WHERE id = $1)",
        )
        .bind(text_channel_id.as_uuid())
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!text_channel_left);
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn thread_pages_sort_filter_and_continue() {
        let pool = test_pool().await;
        let host = &Host::parse("localhost").unwrap();
        let other_host = Host::parse("peer.example").unwrap();
        let ana = UserRef::new("threads-page-ana".into(), host.clone());
        let bo = UserRef::new("threads-page-bo".into(), other_host.clone());
        for user in [&ana, &bo] {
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
            "INSERT INTO servers (title, visibility, discoverable)
            VALUES ('test', 'public', TRUE) RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let parent: Uuid = sqlx::query_scalar("WITH t AS (INSERT INTO text_channels DEFAULT VALUES RETURNING id) INSERT INTO server_channels (server_id, title, kind, text_channel_id, position) SELECT $1, 'f', 'forum', id, 0 FROM t RETURNING id")
            .bind(server)
            .fetch_one(&pool)
            .await
            .unwrap();
        // Created a, b, c in order, with a deleted reply in a, still the
        // latest activity, and b closed
        let mut threads = Vec::new();
        for (title, creator) in [("a", &ana), ("b", &bo), ("c", &ana)] {
            let mut conn = pool.acquire().await.unwrap();
            let new_thread = NewServerThread {
                starter_message_id: None,
                starter_message: None,
                title: Some(title.into()),
                metadata: None,
                first_message: None,
            };
            let (id, text_channel_id) = insert(
                &mut conn,
                server.into(),
                parent.into(),
                &new_thread,
                creator,
            )
            .await
            .unwrap();
            drop(conn);
            sqlx::query("UPDATE server_threads SET created_at = clock_timestamp() WHERE id = $1")
                .bind(id.as_uuid())
                .execute(&pool)
                .await
                .unwrap();
            threads.push((id, text_channel_id));
        }
        message(&pool, threads[0].1.as_uuid(), &ana, true).await;
        sqlx::query(
            "UPDATE server_threads SET archived_at = now() WHERE id = $1",
        )
        .bind(threads[1].0.as_uuid())
        .execute(&pool)
        .await
        .unwrap();
        let titles = |query: ServerThreadPageQuery,
                      joined: Option<Vec<TextChannelId>>| {
            let pool = pool.clone();
            async move {
                let page = list_page(
                    &pool,
                    host,
                    parent.into(),
                    &query,
                    &joined.unwrap_or_default(),
                    &[],
                    10,
                )
                .await
                .unwrap();
                page.threads
                    .into_iter()
                    .map(|thread| thread.title.unwrap())
                    .collect::<Vec<_>>()
            }
        };
        let created = ServerThreadPageQuery {
            sort: ServerThreadSort::Created,
            ..Default::default()
        };
        assert_eq!(titles(created.clone(), None).await, ["c", "b", "a"]);
        assert_eq!(
            titles(ServerThreadPageQuery::default(), None).await,
            ["a", "c", "b"]
        );
        // Pages of one continue in order, ascending too, and the last has no
        // next cursor.
        for (sort, expected) in [
            (ServerThreadSort::Created, ["a", "b", "c"]),
            (ServerThreadSort::LatestActivity, ["b", "c", "a"]),
        ] {
            let mut query = ServerThreadPageQuery {
                sort,
                direction: SortDirection::Ascending,
                ..Default::default()
            };
            let mut paged = Vec::new();
            loop {
                let page =
                    list_page(&pool, host, parent.into(), &query, &[], &[], 1)
                        .await
                        .unwrap();
                paged
                    .extend(page.threads.into_iter().map(|t| t.title.unwrap()));
                match page.next {
                    Some(cursor) => query = query.after(cursor),
                    None => break,
                }
            }
            assert_eq!(paged, expected);
        }
        assert_eq!(
            titles(
                ServerThreadPageQuery {
                    archived: Some(true),
                    ..created.clone()
                },
                None
            )
            .await,
            ["b"]
        );
        let joined = Some(vec![threads[2].1]);
        assert_eq!(
            titles(
                ServerThreadPageQuery {
                    joined: Some(true),
                    ..created.clone()
                },
                joined.clone()
            )
            .await,
            ["c"]
        );
        assert_eq!(
            titles(
                ServerThreadPageQuery {
                    joined: Some(false),
                    ..created.clone()
                },
                joined
            )
            .await,
            ["b", "a"]
        );
        for (title, expected) in
            [(" B", &["b"][..]), ("%", &[]), (" ", &["c", "b", "a"])]
        {
            let query = ServerThreadPageQuery {
                title: Some(title.into()),
                ..created.clone()
            };
            assert_eq!(titles(query, None).await, expected, "{title}");
        }
        // Any part of a creator's names matches, along with their host if the
        // filter has an `@`, or only the whole of one if it is exact.
        sqlx::query(
            "UPDATE users SET display_name = 'Bo the Élan'
            WHERE name = 'threads-page-bo'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let bo_text = format!("Threads-Page-Bo@{other_host}");
        let wrong_host = format!("threads-page-bo@{host}");
        for (creator, matches, matches_exactly) in [
            ("Page-Bo", true, false),
            ("threads-page-bo", true, true),
            (" THE Élan", true, false),
            ("bo the Élan", true, true),
            ("bo%", false, false),
            ("bo@peer", true, false),
            (&bo_text, true, true),
            (&wrong_host, false, false),
            ("@peer", true, false),
            ("@peer.example", true, true),
            ("peer.example", false, false),
        ] {
            for (creator_exact, expected) in
                [(false, matches), (true, matches_exactly)]
            {
                let query = ServerThreadPageQuery {
                    creator: Some(creator.into()),
                    creator_exact,
                    ..created.clone()
                };
                let expected: &[&str] = if expected { &["b"] } else { &[] };
                assert_eq!(
                    titles(query, None).await,
                    expected,
                    "{creator}, exact: {creator_exact}"
                );
            }
        }
        // So do the names that profiles show, along with the username: bo's in
        // the server, and the one that the message that starts c links to.
        sqlx::query("INSERT INTO server_users (server_id, user_name, user_host, role) VALUES ($1, $2, $3, 'member')")
            .bind(server)
            .bind(&bo.name)
            .bind(bo.host.as_str())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO profiles (server_id, user_name, user_host, display_name) VALUES ($1, $2, $3, 'Captain')")
            .bind(server)
            .bind(&bo.name)
            .bind(bo.host.as_str())
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE users SET display_name = 'Ana Lima'
            WHERE name = 'threads-page-ana'",
        )
        .execute(&pool)
        .await
        .unwrap();
        let starter = message(&pool, threads[2].1.as_uuid(), &ana, false).await;
        sqlx::query("WITH p AS (INSERT INTO profiles (server_id, display_name) VALUES ($1, 'Dana <dana@mail.example>') RETURNING id) UPDATE messages SET profile_id = p.id FROM p WHERE messages.id = $2")
            .bind(server)
            .bind(starter)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query(
            "UPDATE server_threads SET starter_message_id = $1 WHERE id = $2",
        )
        .bind(starter)
        .bind(threads[2].0.as_uuid())
        .execute(&pool)
        .await
        .unwrap();
        for (creator, expected) in [
            ("captain", &["b"][..]),
            ("élan", &[]),
            ("page-bo", &["b"]),
            ("dana@mail", &["c"]),
            ("ana lima", &["a"]),
            ("page-ana", &["c", "a"]),
        ] {
            let query = ServerThreadPageQuery {
                creator: Some(creator.into()),
                ..created.clone()
            };
            assert_eq!(titles(query, None).await, expected, "{creator}");
        }
        // The profile is no longer the creator's
        sqlx::query(
            "UPDATE messages SET author_name = $1, author_host = $2
            WHERE id = $3",
        )
        .bind(&bo.name)
        .bind(bo.host.as_str())
        .bind(starter)
        .execute(&pool)
        .await
        .unwrap();
        for (creator, expected) in
            [("dana@mail", &[][..]), ("ana lima", &["c", "a"])]
        {
            let query = ServerThreadPageQuery {
                creator: Some(creator.into()),
                ..created.clone()
            };
            assert_eq!(titles(query, None).await, expected, "{creator}");
        }
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn unread_threads_come_first_on_every_page() {
        let pool = test_pool().await;
        let host = &Host::parse("localhost").unwrap();
        let [reader, other] = ["threads-unread-reader", "threads-unread-other"]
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
            "INSERT INTO servers (title, visibility, discoverable)
            VALUES ('test', 'public', TRUE) RETURNING id",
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
        let mut forums = Vec::new();
        for position in 0..2 {
            let forum: (Uuid, Uuid) = sqlx::query_as("WITH t AS (INSERT INTO text_channels DEFAULT VALUES RETURNING id) INSERT INTO server_channels (server_id, title, kind, text_channel_id, position) SELECT $1, 'f', 'forum', id, $2 FROM t RETURNING id, text_channel_id")
                .bind(server)
                .bind(position)
                .fetch_one(&pool)
                .await
                .unwrap();
            forums.push(forum);
        }
        let (forum, forum_text_channel) = forums[0];
        // Sent this many seconds into 2026
        let send = async |channel: Uuid, author: &UserRef, seconds: i32| {
            let id = message(&pool, channel, author, false).await;
            sqlx::query("UPDATE messages SET created_at = TIMESTAMPTZ '2026-01-01' + make_interval(secs => $2) WHERE id = $1")
                .bind(id)
                .bind(f64::from(seconds))
                .execute(&pool)
                .await
                .unwrap();
            id
        };
        // Moves the reader to a message, or joins them at none
        let read = async |channel: Uuid, message: Option<Uuid>| {
            sqlx::query("INSERT INTO read_positions (user_name, user_host, text_channel_id, server_id, message_id, message_created_at) VALUES ($1, $2, $3, $4, $5, (SELECT created_at FROM messages WHERE id = $5))")
                .bind(&reader.name)
                .bind(reader.host.as_str())
                .bind(channel)
                .bind(server)
                .bind(message)
                .execute(&pool)
                .await
                .unwrap();
        };
        // Posts 1 to 6, oldest first, of which the reader started 5
        let mut posts = Vec::new();
        for n in 1..=6 {
            let author = if n == 5 { &reader } else { &other };
            let starter = send(forum_text_channel, author, n).await;
            let mut conn = pool.acquire().await.unwrap();
            let new_thread = NewServerThread {
                starter_message_id: Some(starter.into()),
                starter_message: None,
                title: Some(n.to_string()),
                metadata: None,
                first_message: None,
            };
            let (id, text_channel_id) = insert(
                &mut conn,
                server.into(),
                forum.into(),
                &new_thread,
                author,
            )
            .await
            .unwrap();
            drop(conn);
            sqlx::query("UPDATE server_threads SET created_at = TIMESTAMPTZ '2026-01-01' + make_interval(secs => $2), archived_at = CASE WHEN $3 THEN now() END WHERE id = $1")
                .bind(id.as_uuid())
                .bind(f64::from(n))
                .bind(n == 6)
                .execute(&pool)
                .await
                .unwrap();
            posts.push((text_channel_id.as_uuid(), starter));
        }
        // They read up to post 1, and post 3 on its own. Of those they are
        // in, 1 has another's reply, and 3 only theirs.
        read(forum_text_channel, Some(posts[0].1)).await;
        sqlx::query("INSERT INTO read_marks (user_name, user_host, text_channel_id, message_id, message_created_at) SELECT $1, $2, text_channel_id, id, created_at FROM messages WHERE id = $3")
            .bind(&reader.name)
            .bind(reader.host.as_str())
            .bind(posts[2].1)
            .execute(&pool)
            .await
            .unwrap();
        for (post, author) in [(0, &other), (2, &reader)] {
            read(posts[post].0, None).await;
            send(posts[post].0, author, 10).await;
        }
        read(forums[1].1, None).await;

        let positions = get_by_user(
            &pool,
            host,
            &reader,
            PositionScope::Channel(&ServerChannelRef::new(
                host.clone(),
                forum.into(),
            )),
        )
        .await
        .unwrap();
        assert_eq!(positions.len(), 3);
        // Summaries count the same ones
        let mut counts = get_summaries(&pool, host, &reader, &positions, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|summary| summary.channel_id == Some(forum.into()))
            .map(|summary| summary.unread_count)
            .collect::<Vec<_>>();
        counts.sort_unstable();
        assert_eq!(counts, [0, 1, 2]);
        let unread_ids =
            get_unread_ids(&pool, forum.into(), &reader, &positions)
                .await
                .unwrap();
        for (direction, expected) in [
            (SortDirection::Descending, ["4", "2", "1", "6", "5", "3"]),
            (SortDirection::Ascending, ["1", "2", "4", "3", "5", "6"]),
        ] {
            let mut query = ServerThreadPageQuery {
                sort: ServerThreadSort::Created,
                direction,
                unread_first: true,
                ..Default::default()
            };
            let mut paged = Vec::new();
            loop {
                let page = list_page(
                    &pool,
                    host,
                    forum.into(),
                    &query,
                    &[],
                    &unread_ids,
                    1,
                )
                .await
                .unwrap();
                paged.extend(
                    page.threads.into_iter().filter_map(|thread| thread.title),
                );
                match page.next {
                    Some(cursor) => query = query.after(cursor),
                    None => break,
                }
            }
            assert_eq!(paged, expected);
        }
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }
}
