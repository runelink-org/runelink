use runelink_types::{
    channel::{TextChannelId, TextChannelOwner},
    host::Host,
    message::{
        Message, MessageContent, MessageId, MessagePage, MessageRef, NewMessage,
    },
    user::{User, UserRef},
};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgExecutor, types::Json};
use time::OffsetDateTime;

use crate::{
    db::DbPool,
    error::{ApiError, ApiResult},
};

#[derive(Clone, Debug, Serialize, Deserialize, sqlx::FromRow)]
pub struct DbMessage {
    pub id: MessageId,
    pub text_channel_id: TextChannelId,
    pub author: Option<Json<User>>,
    pub body: Option<String>,
    pub metadata: Option<serde_json::Value>,
    pub reply_to: Option<MessageId>,
    pub deleted_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    pub edited_at: Option<OffsetDateTime>,
}

impl DbMessage {
    fn into_message(self, host: &Host) -> ApiResult<Message> {
        let content = match (self.body, self.deleted_at) {
            (Some(body), None) => MessageContent::Active {
                body,
                deleted_at: (),
            },
            (None, Some(deleted_at)) => MessageContent::Deleted {
                body: (),
                deleted_at,
            },
            _ => {
                return Err(ApiError::Internal(
                    "Invalid message content state".into(),
                ));
            }
        };
        Ok(Message {
            id: self.id,
            host: host.clone(),
            text_channel_id: self.text_channel_id,
            author: self.author.map(|json_user| json_user.0),
            reply_to: self.reply_to,
            metadata: match self.metadata {
                None => None,
                Some(serde_json::Value::Object(metadata)) => Some(metadata),
                _ => {
                    return Err(ApiError::Internal(
                        "Invalid message metadata".into(),
                    ));
                }
            },
            content,
            created_at: self.created_at,
            updated_at: self.updated_at,
            edited_at: self.edited_at,
        })
    }
}

/// The latest time stored on any of a text channel's messages.
pub async fn latest_time(
    conn: &mut PgConnection,
    text_channel_id: TextChannelId,
) -> ApiResult<Option<OffsetDateTime>> {
    let time = sqlx::query_scalar!(
        "SELECT max(updated_at) FROM messages WHERE text_channel_id = $1;",
        text_channel_id.as_uuid(),
    )
    .fetch_one(conn)
    .await?;
    Ok(time)
}

/// Insert a message with an ID and creation time chosen by the caller.
///
/// A message whose idempotency key was already used fails with
/// [`ApiError::DuplicateMessage`] for the original message when the author
/// sent it, and with a plain conflict otherwise.
pub async fn insert(
    conn: &mut PgConnection,
    host: &Host,
    message_id: MessageId,
    text_channel_id: TextChannelId,
    new_message: &NewMessage,
    created_at: OffsetDateTime,
) -> ApiResult<Message> {
    if let Some(metadata) = &new_message.metadata {
        runelink_types::metadata::validate_metadata(metadata)
            .map_err(ApiError::BadRequest)?;
    }
    let row = sqlx::query_as!(
        DbMessage,
        r#"
        WITH m AS (
            INSERT INTO messages (
                id, text_channel_id, author_name, author_host, body, reply_to,
                metadata, idempotency_key, created_at, updated_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9)
            ON CONFLICT (idempotency_key) DO NOTHING
            RETURNING *
        )
        SELECT
            m.id AS "id!",
            m.text_channel_id AS "text_channel_id!",
            m.body,
            m.metadata,
            m.reply_to AS "reply_to: MessageId",
            m.deleted_at,
            m.created_at AS "created_at!",
            m.updated_at AS "updated_at!",
            m.edited_at,
            to_jsonb(a) AS "author: Json<User>"
        FROM m
        LEFT JOIN users a ON a.name = m.author_name AND a.host = m.author_host;
        "#,
        message_id.as_uuid(),
        text_channel_id.as_uuid(),
        new_message.author.name,
        new_message.author.host.as_str(),
        new_message.body,
        new_message.reply_to.map(|id| id.as_uuid()),
        new_message.metadata.as_ref().map(Json) as _,
        new_message.idempotency_key.map(|key| key.as_uuid()),
        created_at,
    )
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(row) = row {
        return row.into_message(host);
    }
    // Only a used key skips the insert. The message with it committed first, so
    // under READ COMMITTED this statement sees it, unless it was deleted with
    // its channel since. A deleted author no longer matches.
    let original = sqlx::query_scalar!(
        r#"
        SELECT id AS "id: MessageId"
        FROM messages
        WHERE idempotency_key = $1 AND author_name = $2 AND author_host = $3;
        "#,
        new_message.idempotency_key.map(|key| key.as_uuid()),
        new_message.author.name,
        new_message.author.host.as_str(),
    )
    .fetch_optional(conn)
    .await?;
    Err(match original {
        Some(message_id) => ApiError::DuplicateMessage(MessageRef::new(
            host.clone(),
            message_id,
        )),
        None => ApiError::Conflict("Idempotency key already used".into()),
    })
}

/// A page of at most `limit` messages in a text channel, before the `before`
/// message if given. A `before` message outside the text channel is a bad
/// request.
pub async fn get_by_text_channel(
    pool: &DbPool,
    host: &Host,
    text_channel_id: TextChannelId,
    before: Option<MessageId>,
    limit: u32,
) -> ApiResult<MessagePage> {
    let before_created_at = match before {
        Some(message_id) => Some(
            sqlx::query_scalar!(
                r#"
                SELECT created_at
                FROM messages
                WHERE id = $1 AND text_channel_id = $2;
                "#,
                message_id.as_uuid(),
                text_channel_id.as_uuid(),
            )
            .fetch_optional(pool)
            .await?
            .ok_or_else(|| {
                ApiError::BadRequest(
                    "The `before` message isn't in the text channel".into(),
                )
            })?,
        ),
        None => None,
    };
    // Channel actors give messages increasing times, but older messages may
    // share one, so the ID breaks ties. Without a `before` message, the
    // bounds are past every message, which plans better than `$2 IS NULL OR`.
    // One extra message tells whether there are more.
    let rows = sqlx::query_as!(
        DbMessage,
        r#"
        SELECT
            m.id AS "id!",
            m.text_channel_id AS "text_channel_id!",
            m.body,
            m.metadata,
            m.reply_to AS "reply_to: MessageId",
            m.deleted_at,
            m.created_at AS "created_at!",
            m.updated_at AS "updated_at!",
            m.edited_at,
            to_jsonb(a) AS "author: Json<User>"
        FROM messages m
        LEFT JOIN users a ON a.name = m.author_name AND a.host = m.author_host
        WHERE m.text_channel_id = $1
            AND (m.created_at, m.id) < (
                COALESCE($2, 'infinity'::timestamptz),
                COALESCE($3, 'ffffffff-ffff-ffff-ffff-ffffffffffff'::uuid)
            )
        ORDER BY m.created_at DESC, m.id DESC
        LIMIT $4;
        "#,
        text_channel_id.as_uuid(),
        before_created_at,
        before.map(|message_id| message_id.as_uuid()),
        i64::from(limit) + 1,
    )
    .fetch_all(pool)
    .await?;
    let has_more = rows.len() > limit as usize;
    let messages = rows
        .into_iter()
        .take(limit as usize)
        .map(|row| row.into_message(host))
        .collect::<ApiResult<_>>()?;
    Ok(MessagePage { messages, has_more })
}

pub async fn get_by_id(
    executor: impl PgExecutor<'_>,
    host: &Host,
    msg_id: MessageId,
) -> ApiResult<Message> {
    let db_message = sqlx::query_as!(
        DbMessage,
        r#"
        SELECT
            m.id AS "id!",
            m.text_channel_id AS "text_channel_id!",
            m.body,
            m.metadata,
            m.reply_to AS "reply_to: MessageId",
            m.deleted_at,
            m.created_at AS "created_at!",
            m.updated_at AS "updated_at!",
            m.edited_at,
            to_jsonb(a) AS "author: Json<User>"
        FROM messages m
        LEFT JOIN users a ON a.name = m.author_name AND a.host = m.author_host
        WHERE m.id = $1;
        "#,
        msg_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    db_message.into_message(host)
}

/// Where a message lives on this host, and its author if they still exist.
#[derive(Debug)]
pub struct MessageLocation {
    pub message_id: MessageId,
    /// This host.
    pub host: Host,
    pub owner: TextChannelOwner,
    pub text_channel_id: TextChannelId,
    pub author: Option<UserRef>,
}

/// Get where a message lives and who wrote it.
pub async fn get_location(
    pool: &DbPool,
    host: &Host,
    message_id: MessageId,
) -> ApiResult<MessageLocation> {
    let row = sqlx::query!(
        r#"
        SELECT c.server_id AS "server_id?", d.id AS "dm_channel_id?",
            m.text_channel_id AS "text_channel_id!", m.author_name,
            m.author_host AS "author_host: Host"
        FROM messages m
        LEFT JOIN server_channels c ON c.text_channel_id = m.text_channel_id
        LEFT JOIN dm_channels d ON d.text_channel_id = m.text_channel_id
        WHERE m.id = $1
        "#,
        message_id.as_uuid(),
    )
    .fetch_one(pool)
    .await?;
    let owner = super::channels::owner(row.server_id, row.dm_channel_id)?;
    let author = row
        .author_name
        .zip(row.author_host)
        .map(|(name, host)| UserRef::new(name, host));
    Ok(MessageLocation {
        message_id,
        host: host.clone(),
        owner,
        text_channel_id: row.text_channel_id.into(),
        author,
    })
}

/// Retain identity and relationships, clear text, and preserve the first
/// deletion time. `now` is the deletion time, chosen by the caller.
pub async fn delete(
    conn: &mut PgConnection,
    host: &Host,
    text_channel_id: TextChannelId,
    message_id: MessageId,
    now: OffsetDateTime,
) -> ApiResult<Message> {
    sqlx::query!(
        r#"
        UPDATE messages
        SET body = NULL, metadata = NULL, deleted_at = $3, updated_at = $3
        WHERE id = $1 AND text_channel_id = $2 AND deleted_at IS NULL;
        "#,
        message_id.as_uuid(),
        text_channel_id.as_uuid(),
        now,
    )
    .execute(&mut *conn)
    .await?;
    let message = get_by_id(conn, host, message_id).await?;
    if message.text_channel_id != text_channel_id {
        return Err(ApiError::NotFound);
    }
    Ok(message)
}

/// Edit a message. `now` is the edit time, chosen by the caller.
pub async fn update(
    conn: &mut PgConnection,
    host: &Host,
    text_channel_id: TextChannelId,
    message_id: MessageId,
    update: &runelink_types::message::MessageUpdate,
    now: OffsetDateTime,
) -> ApiResult<Message> {
    if update
        .body
        .as_ref()
        .is_some_and(|body| body.trim().is_empty())
    {
        return Err(ApiError::BadRequest("Message cannot be empty".into()));
    }
    if let Some(Some(metadata)) = &update.metadata {
        runelink_types::metadata::validate_metadata(metadata)
            .map_err(ApiError::BadRequest)?;
    }
    let mut row = sqlx::query_as::<_, DbMessage>(
        r#"
        SELECT m.id, m.text_channel_id, m.body, m.metadata, m.reply_to, m.deleted_at,
            m.created_at, m.updated_at, m.edited_at, to_jsonb(a) AS author
        FROM messages m
        LEFT JOIN users a ON a.name = m.author_name AND a.host = m.author_host
        WHERE m.id = $1 AND m.text_channel_id = $2
    "#,
    )
    .bind(message_id)
    .bind(text_channel_id)
    .fetch_one(&mut *conn)
    .await?;
    if row.deleted_at.is_some() {
        return Err(ApiError::Conflict("Message was deleted".into()));
    }
    if row.updated_at != update.expected_updated_at {
        return Err(ApiError::Conflict(
            "Message changed. Reload it before saving.".into(),
        ));
    }
    let body = update.body.as_ref().or(row.body.as_ref());
    let metadata = update
        .metadata
        .as_ref()
        .map(|value| value.clone().map(serde_json::Value::Object))
        .unwrap_or_else(|| row.metadata.clone());
    if body != row.body.as_ref() || metadata != row.metadata {
        sqlx::query(
            r#"
            UPDATE messages
            SET body = $2, metadata = $3, edited_at = $4, updated_at = $4
            WHERE id = $1
        "#,
        )
        .bind(message_id)
        .bind(body)
        .bind(&metadata)
        .bind(now)
        .execute(&mut *conn)
        .await?;
        row.body = body.cloned();
        row.metadata = metadata;
        row.updated_at = now;
        row.edited_at = Some(now);
    }
    row.into_message(host)
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;
    use uuid::Uuid;

    // Use one connection and roll back every test mutation. No database creation
    // privileges are needed, and other host connections cannot see the fixtures.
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

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn deletion_clears_text_and_preserves_replies() {
        let pool = test_pool().await;
        let host = &Host::parse("localhost").unwrap();
        let channel: Uuid = sqlx::query_scalar(
            "INSERT INTO text_channels DEFAULT VALUES RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        let original: Uuid = sqlx::query_scalar("INSERT INTO messages (text_channel_id, body) VALUES ($1, 'sensitive text') RETURNING id")
            .bind(channel).fetch_one(&pool).await.unwrap();
        let reply: Uuid = sqlx::query_scalar("INSERT INTO messages (text_channel_id, body, reply_to) VALUES ($1, 'reply', $2) RETURNING id")
            .bind(channel).bind(original).fetch_one(&pool).await.unwrap();
        let before = get_by_id(&pool, host, original.into()).await.unwrap();
        let mut conn = pool.acquire().await.unwrap();
        let deleted_at = before.created_at + time::Duration::seconds(1);
        let deleted = delete(
            &mut conn,
            host,
            channel.into(),
            original.into(),
            deleted_at,
        )
        .await
        .unwrap();
        assert!(matches!(
            deleted.content,
            MessageContent::Deleted { deleted_at: at, .. } if at == deleted_at
        ));
        assert_eq!(before.id, deleted.id);
        assert_eq!(before.created_at, deleted.created_at);
        // A later deletion keeps the first deletion time.
        let later = deleted_at + time::Duration::seconds(1);
        assert_eq!(
            delete(&mut conn, host, channel.into(), original.into(), later)
                .await
                .unwrap(),
            deleted
        );
        drop(conn);
        assert_eq!(
            get_by_id(&pool, host, reply.into()).await.unwrap().reply_to,
            Some(original.into())
        );
        assert_eq!(
            get_by_text_channel(&pool, host, channel.into(), None, 10)
                .await
                .unwrap()
                .messages
                .len(),
            2
        );

        // The schema permits cross-channel replies, including to deleted targets.
        let other: Uuid = sqlx::query_scalar(
            "INSERT INTO text_channels DEFAULT VALUES RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO messages (text_channel_id, body, reply_to) VALUES ($1, 'future cross-channel reply', $2)")
            .bind(other).bind(original).execute(&pool).await.unwrap();
        // Physical channel deletion must not cascade into replies in other channels.
        sqlx::query("DELETE FROM text_channels WHERE id = $1")
            .bind(channel)
            .execute(&pool)
            .await
            .unwrap();
        let remaining =
            get_by_text_channel(&pool, host, other.into(), None, 10)
                .await
                .unwrap()
                .messages;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].reply_to, None);
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn pages_cover_a_channel_newest_first_without_gaps() {
        let pool = test_pool().await;
        let host = &Host::parse("localhost").unwrap();
        let channel: Uuid = sqlx::query_scalar(
            "INSERT INTO text_channels DEFAULT VALUES RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        // Two messages share a time, as older messages may, and a limit of 3
        // ends the first page between them.
        let mut expected = Vec::new();
        for seconds in [0, 1, 1, 2, 3] {
            let id: Uuid = sqlx::query_scalar("INSERT INTO messages (text_channel_id, body, created_at) VALUES ($1, 'text', TIMESTAMPTZ '2026-01-01' + make_interval(secs => $2)) RETURNING id")
                .bind(channel).bind(f64::from(seconds)).fetch_one(&pool).await.unwrap();
            expected.push((seconds, id));
        }
        expected.sort();
        expected.reverse();
        let expected: Vec<MessageId> =
            expected.into_iter().map(|(_, id)| id.into()).collect();

        let ids = |page: &MessagePage| -> Vec<MessageId> {
            page.messages.iter().map(|m| m.id).collect()
        };
        let first = get_by_text_channel(&pool, host, channel.into(), None, 3)
            .await
            .unwrap();
        assert_eq!(ids(&first), expected[..3]);
        assert!(first.has_more);
        let second = get_by_text_channel(
            &pool,
            host,
            channel.into(),
            Some(expected[2]),
            3,
        )
        .await
        .unwrap();
        assert_eq!(ids(&second), expected[3..]);
        assert!(!second.has_more);
        // A page that ends exactly at the oldest message has no more.
        let all = get_by_text_channel(&pool, host, channel.into(), None, 5)
            .await
            .unwrap();
        assert_eq!(ids(&all), expected);
        assert!(!all.has_more);

        // A `before` message in another channel is refused.
        let other: Uuid = sqlx::query_scalar(
            "INSERT INTO text_channels DEFAULT VALUES RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(matches!(
            get_by_text_channel(
                &pool,
                host,
                other.into(),
                Some(expected[0]),
                2
            )
            .await,
            Err(ApiError::BadRequest(_))
        ));
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn database_rejects_inconsistent_content_states() {
        let pool = test_pool().await;
        let channel: Uuid = sqlx::query_scalar(
            "INSERT INTO text_channels DEFAULT VALUES RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        for (body, deleted_at) in [
            (None, None),
            (Some("leaked text"), Some(OffsetDateTime::now_utc())),
        ] {
            sqlx::query("SAVEPOINT invalid_state")
                .execute(&pool)
                .await
                .unwrap();
            assert!(sqlx::query("INSERT INTO messages (text_channel_id, body, deleted_at) VALUES ($1, $2, $3)")
                .bind(channel).bind(body).bind(deleted_at).execute(&pool).await.is_err());
            sqlx::query("ROLLBACK TO SAVEPOINT invalid_state")
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }
}
