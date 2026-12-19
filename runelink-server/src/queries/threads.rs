//! Threads beneath server channels, each owning a text channel.

use runelink_types::{
    channel::{ServerChannelId, TextChannelId},
    host::Host,
    message::{MessageId, MessageReplyPreview, NewMessage},
    read_position::MessagePosition,
    server::ServerId,
    thread::{
        NewServerThread, ServerThread, ServerThreadId, ServerThreadUpdate,
    },
    user::{User, UserRef},
};
use sqlx::{PgConnection, PgExecutor, types::Json};
use time::OffsetDateTime;
use uuid::Uuid;

use super::messages::content;
use crate::error::{ApiError, ApiResult};

// Nullable database columns are confined to this boundary.
struct ThreadRow {
    id: Uuid,
    server_id: Uuid,
    parent_channel_id: Uuid,
    text_channel_id: Uuid,
    starter_message_id: Option<Uuid>,
    title: Option<String>,
    metadata: Option<serde_json::Value>,
    archived_at: Option<OffsetDateTime>,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
    creator: Option<Json<User>>,
    starter_author: Option<Json<User>>,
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
                to_jsonb(c) AS "creator: Json<User>",
                to_jsonb(sa) AS "starter_author: Json<User>",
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

/// The threads in a server that aren't archived, latest activity first.
pub async fn list_active_by_server(
    executor: impl PgExecutor<'_>,
    host: &Host,
    server_id: ServerId,
) -> ApiResult<Vec<ServerThread>> {
    query_threads!(
        r#"
        WHERE t.server_id = $1 AND t.archived_at IS NULL
        ORDER BY COALESCE(latest.created_at, t.created_at) DESC, t.id DESC
        "#,
        server_id.as_uuid(),
    )
    .fetch_all(executor)
    .await?
    .into_iter()
    .map(|row| row.into_thread(host))
    .collect()
}

/// Every thread beneath a server channel, latest activity first.
pub async fn list_by_channel(
    executor: impl PgExecutor<'_>,
    host: &Host,
    channel_id: ServerChannelId,
) -> ApiResult<Vec<ServerThread>> {
    query_threads!(
        r#"
        WHERE t.parent_channel_id = $1
        ORDER BY COALESCE(latest.created_at, t.created_at) DESC, t.id DESC
        "#,
        channel_id.as_uuid(),
    )
    .fetch_all(executor)
    .await?
    .into_iter()
    .map(|row| row.into_thread(host))
    .collect()
}

/// A thread's server and creator, which its permissions depend on.
pub async fn get_access(
    executor: impl PgExecutor<'_>,
    thread_id: ServerThreadId,
) -> ApiResult<(ServerId, Option<UserRef>)> {
    let row = sqlx::query!(
        r#"
        SELECT server_id, creator_name, creator_host AS "creator_host: Host"
        FROM server_threads
        WHERE id = $1
        "#,
        thread_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    let creator = match (row.creator_name, row.creator_host) {
        (Some(name), Some(host)) => Some(UserRef::new(name, host)),
        _ => None,
    };
    Ok((row.server_id.into(), creator))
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
    use runelink_types::message::MessageContent;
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

    async fn message(
        pool: &PgPool,
        text_channel: Uuid,
        author: &UserRef,
        deleted: bool,
    ) -> Uuid {
        sqlx::query_scalar(
            "INSERT INTO messages (text_channel_id, author_name, author_host, body, deleted_at, created_at)
            VALUES ($1, $2, $3, CASE WHEN $4 THEN NULL ELSE 'text' END,
                CASE WHEN $4 THEN NOW() END, clock_timestamp())
            RETURNING id",
        )
        .bind(text_channel)
        .bind(&author.name)
        .bind(author.host.as_str())
        .bind(deleted)
        .fetch_one(pool)
        .await
        .unwrap()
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
            "INSERT INTO servers (title) VALUES ('test') RETURNING id",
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
            idempotency_key: Some(key),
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
            list_active_by_server(&pool, host, server.into())
                .await
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            list_by_channel(&pool, host, parent.into())
                .await
                .unwrap()
                .len(),
            1
        );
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
}
