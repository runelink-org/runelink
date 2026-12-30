use runelink_client::validation::validate_message_body;
use runelink_types::{
    asset::{Asset, AssetId, MAX_ATTACHMENTS},
    channel::{TextChannelId, TextChannelOwner},
    host::Host,
    message::{
        Message, MessageContent, MessageId, MessagePage, MessagePageCursor,
        MessagePagePosition, MessageRef, MessageReplyPreview, NewMessage,
    },
    profile::Profile,
    thread::ServerThreadId,
    user::{User, UserRef},
};
use serde::{Deserialize, Serialize};
use sqlx::{PgConnection, PgExecutor, types::Json};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    db::DbPool,
    error::{ApiError, ApiResult},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DbMessage {
    pub id: MessageId,
    pub text_channel_id: TextChannelId,
    pub author: Option<Json<User>>,
    pub profile: Option<Json<Profile>>,
    pub body: Option<String>,
    pub metadata: Option<serde_json::Value>,
    /// Without the ones that were deleted.
    pub attachments: Option<Json<Vec<Asset>>>,
    pub reply_to: Option<MessageId>,
    pub deleted_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    pub displayed_created_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    pub edited_at: Option<OffsetDateTime>,
    /// The message replied to, if any.
    pub reply_author: Option<Json<User>>,
    pub reply_profile: Option<Json<Profile>>,
    pub reply_body: Option<String>,
    pub reply_deleted_at: Option<OffsetDateTime>,
    /// The thread started from the message, if any.
    pub thread_id: Option<ServerThreadId>,
}

/// Query [`DbMessage`]s from messages `m` with their authors, the messages
/// they reply to, and the threads started from them. `$from` is the table or
/// CTE name that `m` aliases, `$prefix` comes before the `SELECT`, such as a
/// `WITH` clause, and `$suffix` after the joins. Each is a string literal, so
/// the query is still checked.
macro_rules! query_messages {
    ($prefix:tt, $from:tt, $suffix:tt $(, $arg:expr)* $(,)?) => {
        sqlx::query_as!(
            DbMessage,
            $prefix
                + r#"
                SELECT
                    m.id AS "id!",
                    m.text_channel_id AS "text_channel_id!",
                    m.body,
                    m.metadata,
                    m.reply_to AS "reply_to: MessageId",
                    m.deleted_at,
                    m.created_at AS "created_at!",
                    m.displayed_created_at,
                    m.updated_at AS "updated_at!",
                    m.edited_at,
                    to_jsonb(a) - 'bio' AS "author: Json<User>",
                    to_jsonb(p) - 'bio' AS "profile: Json<Profile>",
                    (
                        SELECT jsonb_agg(to_jsonb(f) ORDER BY l.position)
                        FROM jsonb_array_elements_text(m.attachments)
                            WITH ORDINALITY AS l (id, position)
                        -- As a join, it can scan every asset, since the
                        -- planner expects 100 attachments
                        CROSS JOIN LATERAL (
                            SELECT id, name, content_type, size FROM assets
                            WHERE id = l.id::uuid LIMIT 1
                        ) f
                    ) AS "attachments: Json<Vec<Asset>>",
                    r.body AS "reply_body?",
                    r.deleted_at AS "reply_deleted_at?",
                    to_jsonb(ra) - 'bio' AS "reply_author: Json<User>",
                    to_jsonb(rp) - 'bio' AS "reply_profile: Json<Profile>",
                    th.id AS "thread_id?: ServerThreadId"
                FROM "#
                + $from
                + r#" m
                LEFT JOIN users a
                    ON a.name = m.author_name AND a.host = m.author_host
                LEFT JOIN profiles p ON p.id = m.profile_id
                LEFT JOIN messages r
                    ON r.id = m.reply_to
                    AND r.text_channel_id = m.text_channel_id
                LEFT JOIN users ra
                    ON ra.name = r.author_name AND ra.host = r.author_host
                LEFT JOIN profiles rp ON rp.id = r.profile_id
                LEFT JOIN server_threads th ON th.starter_message_id = m.id
                "#
                + $suffix
            $(, $arg)*
        )
    };
}

/// Validate the wire form of a message's content, which has nullable `body`
/// and `deleted_at` fields.
pub(super) fn content(
    body: Option<String>,
    deleted_at: Option<OffsetDateTime>,
) -> ApiResult<MessageContent> {
    match (body, deleted_at) {
        (Some(body), None) => Ok(MessageContent::Active {
            body,
            deleted_at: (),
        }),
        (None, Some(deleted_at)) => Ok(MessageContent::Deleted {
            body: (),
            deleted_at,
        }),
        _ => Err(ApiError::Internal("Invalid message content state".into())),
    }
}

impl DbMessage {
    fn into_message(self, host: &Host) -> ApiResult<Message> {
        // The join only finds the message replied to in the same text
        // channel, so that a reply never shows another channel's text.
        let reply_preview = match (self.reply_body, self.reply_deleted_at) {
            (None, None) => None,
            (body, deleted_at) => Some(MessageReplyPreview {
                author: self.reply_author.map(|json_user| json_user.0),
                profile: self.reply_profile.map(|profile| profile.0),
                content: content(body, deleted_at)?,
            }),
        };
        Ok(Message {
            id: self.id,
            host: host.clone(),
            text_channel_id: self.text_channel_id,
            author: self.author.map(|json_user| json_user.0),
            profile: self.profile.map(|profile| profile.0),
            reply_to: self.reply_to,
            reply_preview,
            thread_id: self.thread_id,
            metadata: match self.metadata {
                None => None,
                Some(serde_json::Value::Object(metadata)) => Some(metadata),
                _ => {
                    return Err(ApiError::Internal(
                        "Invalid message metadata".into(),
                    ));
                }
            },
            attachments: self
                .attachments
                .map(|attachments| attachments.0)
                .unwrap_or_default(),
            reactions: None,
            content: content(self.body, self.deleted_at)?,
            created_at: self.created_at,
            displayed_created_at: self.displayed_created_at,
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
///
/// A message with attachments has to be rolled back if this fails.
pub async fn insert(
    conn: &mut PgConnection,
    host: &Host,
    message_id: MessageId,
    text_channel_id: TextChannelId,
    new_message: &NewMessage,
    created_at: OffsetDateTime,
) -> ApiResult<Message> {
    check_body(&new_message.body)?;
    if let Some(metadata) = &new_message.metadata {
        runelink_types::metadata::validate_metadata(metadata)
            .map_err(ApiError::BadRequest)?;
    }
    let displayed_created_at = new_message
        .displayed_created_at
        .map(crate::db::to_microseconds);
    if displayed_created_at.is_some_and(|time| !crate::db::is_storable(time)) {
        return Err(ApiError::BadRequest(
            "The displayed time must be between the years 0 and 9999".into(),
        ));
    }
    let attachments = &new_message.attachments;
    check_attachment_count(attachments)?;
    let row = query_messages!(
        r#"
        WITH inserted AS (
            INSERT INTO messages (
                id, text_channel_id, author_name, author_host, body, reply_to,
                metadata, idempotency_key, created_at, updated_at, attachments,
                profile_id, displayed_created_at
            )
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $9, $10, $11, $12)
            ON CONFLICT (idempotency_key) DO NOTHING
            RETURNING *
        ), activity AS (
            -- Every insert of messages must do this too, in the same
            -- statement, so that it locks the thread before the text channel,
            -- as deleting the thread does
            UPDATE server_threads t SET latest_message_at = i.created_at
            FROM inserted i WHERE t.text_channel_id = i.text_channel_id
        )
        "#,
        "inserted",
        "",
        message_id.as_uuid(),
        text_channel_id.as_uuid(),
        new_message.author.name,
        new_message.author.host.as_str(),
        new_message.body,
        new_message.reply_to.map(|id| id.as_uuid()),
        new_message.metadata.as_ref().map(Json) as _,
        new_message.idempotency_key.map(|key| key.as_uuid()),
        created_at,
        (!attachments.is_empty()).then_some(Json(attachments)) as _,
        new_message.profile_id.map(|id| id.as_uuid()),
        displayed_created_at,
    )
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(row) = row {
        if !attachments.is_empty() {
            super::assets::attach(
                conn,
                text_channel_id,
                message_id,
                &new_message.author,
                attachments,
            )
            .await?;
        }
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

fn check_attachment_count(attachments: &[AssetId]) -> ApiResult<()> {
    if attachments.len() > MAX_ATTACHMENTS {
        return Err(ApiError::BadRequest(format!(
            "Messages can have at most {MAX_ATTACHMENTS} attachments"
        )));
    }
    Ok(())
}

/// A page of at most `limit` messages in a text channel, newest first, at the
/// cursor if given. A cursor message outside the text channel is a bad
/// request. An `around` page should be read in one snapshot, such as
/// from `db::begin_snapshot`, so that both of its sides agree.
pub async fn get_by_text_channel(
    conn: &mut PgConnection,
    host: &Host,
    text_channel_id: TextChannelId,
    cursor: Option<MessagePageCursor>,
    limit: u32,
) -> ApiResult<MessagePage> {
    let Some(cursor) = cursor else {
        let (older, has_more_before) =
            older_than(conn, text_channel_id, None, limit).await?;
        return page(host, Vec::new(), None, older, has_more_before, false);
    };
    let (bound, center) = match cursor.position() {
        MessagePagePosition::Message(message_id) => {
            let center = query_messages!(
                "",
                "messages",
                "WHERE m.id = $1 AND m.text_channel_id = $2;",
                message_id.as_uuid(),
                text_channel_id.as_uuid(),
            )
            .fetch_optional(&mut *conn)
            .await?
            .ok_or_else(|| {
                ApiError::BadRequest(format!(
                    "The `{}` message isn't in the text channel",
                    cursor.name()
                ))
            })?;
            ((center.created_at, center.id.as_uuid()), Some(center))
        }
        // The nil ID is below every other, so messages created at the time
        // are after it.
        MessagePagePosition::Time(time) => ((time, Uuid::nil()), None),
    };
    // The cursor message itself is past the end of a page before or after it,
    // so there is more that way. A time may have nothing past it.
    match cursor {
        MessagePageCursor::Before(_) => {
            let (older, has_more_before) =
                older_than(conn, text_channel_id, Some(bound), limit).await?;
            let has_more_after = center.is_some()
                || newer_than(conn, text_channel_id, bound, 0).await?.1;
            page(
                host,
                Vec::new(),
                None,
                older,
                has_more_before,
                has_more_after,
            )
        }
        MessagePageCursor::After(_) => {
            let (newer, has_more_after) =
                newer_than(conn, text_channel_id, bound, limit).await?;
            let has_more_before = center.is_some()
                || older_than(conn, text_channel_id, Some(bound), 0).await?.1;
            page(
                host,
                newer,
                None,
                Vec::new(),
                has_more_before,
                has_more_after,
            )
        }
        MessagePageCursor::Around(_) => {
            let rest = limit - u32::from(center.is_some());
            let older_limit = rest / 2;
            let (older, has_more_before) =
                older_than(conn, text_channel_id, Some(bound), older_limit)
                    .await?;
            let (newer, has_more_after) =
                newer_than(conn, text_channel_id, bound, rest - older_limit)
                    .await?;
            page(host, newer, center, older, has_more_before, has_more_after)
        }
    }
}

/// Build a page from the messages `newer` than the cursor, oldest first, the
/// `center` cursor message, and the messages `older` than it, newest first.
fn page(
    host: &Host,
    newer: Vec<DbMessage>,
    center: Option<DbMessage>,
    older: Vec<DbMessage>,
    has_more_before: bool,
    has_more_after: bool,
) -> ApiResult<MessagePage> {
    let messages = newer
        .into_iter()
        .rev()
        .chain(center)
        .chain(older)
        .map(|row| row.into_message(host))
        .collect::<ApiResult<_>>()?;
    Ok(MessagePage {
        messages,
        has_more_before,
        has_more_after,
    })
}

// Channel actors give messages increasing times, but older messages may share
// one, so the ID breaks ties. Each query gets one extra message, which tells
// whether there are more.

/// Up to `limit` messages before the `bound` time and ID, or the newest
/// messages without one, newest first, and whether there are more.
async fn older_than(
    conn: &mut PgConnection,
    text_channel_id: TextChannelId,
    bound: Option<(OffsetDateTime, Uuid)>,
    limit: u32,
) -> ApiResult<(Vec<DbMessage>, bool)> {
    // Without a bound, the bounds are past every message, which plans better
    // than `$2 IS NULL OR`.
    let rows = query_messages!(
        "",
        "messages",
        r#"
        WHERE m.text_channel_id = $1
            AND (m.created_at, m.id) < (
                COALESCE($2, 'infinity'::timestamptz),
                COALESCE($3, 'ffffffff-ffff-ffff-ffff-ffffffffffff'::uuid)
            )
        ORDER BY m.created_at DESC, m.id DESC
        LIMIT $4;
        "#,
        text_channel_id.as_uuid(),
        bound.map(|(created_at, _)| created_at),
        bound.map(|(_, id)| id),
        i64::from(limit) + 1,
    )
    .fetch_all(conn)
    .await?;
    Ok(take_page(rows, limit))
}

/// Up to `limit` messages after the `bound` time and ID, oldest first, and
/// whether there are more.
async fn newer_than(
    conn: &mut PgConnection,
    text_channel_id: TextChannelId,
    (created_at, id): (OffsetDateTime, Uuid),
    limit: u32,
) -> ApiResult<(Vec<DbMessage>, bool)> {
    let rows = query_messages!(
        "",
        "messages",
        r#"
        WHERE m.text_channel_id = $1 AND (m.created_at, m.id) > ($2, $3)
        ORDER BY m.created_at, m.id
        LIMIT $4;
        "#,
        text_channel_id.as_uuid(),
        created_at,
        id,
        i64::from(limit) + 1,
    )
    .fetch_all(conn)
    .await?;
    Ok(take_page(rows, limit))
}

/// The first `limit` rows of a query for one more, and whether it got more.
fn take_page(mut rows: Vec<DbMessage>, limit: u32) -> (Vec<DbMessage>, bool) {
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    (rows, has_more)
}

pub async fn get_by_id(
    executor: impl PgExecutor<'_>,
    host: &Host,
    msg_id: MessageId,
) -> ApiResult<Message> {
    let db_message =
        query_messages!("", "messages", "WHERE m.id = $1;", msg_id.as_uuid(),)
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
        SELECT COALESCE(c.server_id, t.server_id) AS "server_id?",
            d.id AS "dm_channel_id?",
            m.text_channel_id AS "text_channel_id!", m.author_name,
            m.author_host AS "author_host: Host"
        FROM messages m
        LEFT JOIN server_channels c ON c.text_channel_id = m.text_channel_id
        LEFT JOIN server_threads t ON t.text_channel_id = m.text_channel_id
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

/// Retain identity and relationships, clear text and what is shown in place of
/// the author and time, delete the attachments sent with it and the reactions
/// to it, and preserve the first deletion time. `now` is the deletion time,
/// chosen by the caller.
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
        SET body = NULL, metadata = NULL, attachments = NULL,
            profile_id = NULL, displayed_created_at = NULL,
            reactions_updated_at = NULL, deleted_at = $3, updated_at = $3
        WHERE id = $1 AND text_channel_id = $2 AND deleted_at IS NULL;
        "#,
        message_id.as_uuid(),
        text_channel_id.as_uuid(),
        now,
    )
    .execute(&mut *conn)
    .await?;
    let message = get_by_id(&mut *conn, host, message_id).await?;
    if message.text_channel_id != text_channel_id {
        return Err(ApiError::NotFound);
    }
    sqlx::query!(
        "DELETE FROM message_reactions WHERE message_id = $1;",
        message_id.as_uuid(),
    )
    .execute(&mut *conn)
    .await?;
    super::assets::delete_by_message(conn, message_id, &[]).await?;
    Ok(message)
}

fn check_body(body: &str) -> ApiResult<()> {
    validate_message_body(body)
        .map_err(|error| ApiError::invalid_field("body", error))
}

/// Edit a message, which has to be rolled back if this fails. `now` is the
/// edit time, chosen by the caller.
pub async fn update(
    conn: &mut PgConnection,
    host: &Host,
    text_channel_id: TextChannelId,
    message_id: MessageId,
    update: &runelink_types::message::MessageUpdate,
    now: OffsetDateTime,
) -> ApiResult<Message> {
    if let Some(body) = &update.body {
        check_body(body)?;
    }
    if let Some(Some(metadata)) = &update.metadata {
        runelink_types::metadata::validate_metadata(metadata)
            .map_err(ApiError::BadRequest)?;
    }
    if let Some(attachments) = &update.attachments {
        check_attachment_count(attachments)?;
    }
    let row = query_messages!(
        "",
        "messages",
        "WHERE m.id = $1 AND m.text_channel_id = $2;",
        message_id.as_uuid(),
        text_channel_id.as_uuid(),
    )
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
    let old_attachments = row.attachments.iter().flat_map(|assets| &assets.0);
    let attachments = update.attachments.as_ref().filter(|attachments| {
        !old_attachments
            .map(|asset| &asset.id)
            .eq(attachments.iter())
    });
    if body == row.body.as_ref()
        && metadata == row.metadata
        && attachments.is_none()
    {
        return row.into_message(host);
    }
    sqlx::query(
        r#"
        UPDATE messages
        SET body = $2, metadata = $3, edited_at = $4, updated_at = $4,
            attachments = COALESCE($5, attachments)
        WHERE id = $1
        "#,
    )
    .bind(message_id)
    .bind(body)
    .bind(&metadata)
    .bind(now)
    .bind(attachments.map(Json))
    .execute(&mut *conn)
    .await?;
    if let Some(attachments) = attachments {
        // Those of deleted users can't be edited
        let author = row.author.ok_or(ApiError::NotFound)?.0;
        super::assets::delete_by_message(&mut *conn, message_id, attachments)
            .await?;
        super::assets::attach(
            &mut *conn,
            text_channel_id,
            message_id,
            &author.as_ref(),
            attachments,
        )
        .await?;
    }
    get_by_id(conn, host, message_id).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use runelink_types::message::MessageUpdate;
    use sqlx::PgPool;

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
            get_by_text_channel(
                &mut pool.acquire().await.unwrap(),
                host,
                channel.into(),
                None,
                10
            )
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
        let cross: Uuid = sqlx::query_scalar("INSERT INTO messages (text_channel_id, body, reply_to) VALUES ($1, 'future cross-channel reply', $2) RETURNING id")
            .bind(other).bind(original).fetch_one(&pool).await.unwrap();
        // It doesn't show the other channel's message.
        assert_eq!(
            get_by_id(&pool, host, cross.into())
                .await
                .unwrap()
                .reply_preview,
            None
        );
        // Physical channel deletion must not cascade into replies in other channels.
        sqlx::query("DELETE FROM text_channels WHERE id = $1")
            .bind(channel)
            .execute(&pool)
            .await
            .unwrap();
        let remaining = get_by_text_channel(
            &mut pool.acquire().await.unwrap(),
            host,
            other.into(),
            None,
            10,
        )
        .await
        .unwrap()
        .messages;
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].reply_to, None);
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }

    /// A text channel with five messages, two of which share a time, as
    /// older messages may, and their IDs newest first.
    async fn paged_channel(pool: &PgPool) -> (Uuid, Vec<MessageId>) {
        let channel: Uuid = sqlx::query_scalar(
            "INSERT INTO text_channels DEFAULT VALUES RETURNING id",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        let mut messages = Vec::new();
        for seconds in [0, 1, 1, 2, 3] {
            let id: Uuid = sqlx::query_scalar("INSERT INTO messages (text_channel_id, body, created_at) VALUES ($1, 'text', TIMESTAMPTZ '2026-01-01' + make_interval(secs => $2)) RETURNING id")
                .bind(channel).bind(f64::from(seconds)).fetch_one(pool).await.unwrap();
            messages.push((seconds, id));
        }
        messages.sort();
        messages.reverse();
        let ids = messages.into_iter().map(|(_, id)| id.into()).collect();
        (channel, ids)
    }

    /// A page's message IDs and its `has_more_before` and `has_more_after`.
    async fn page_of(
        pool: &PgPool,
        channel: Uuid,
        cursor: Option<MessagePageCursor>,
        limit: u32,
    ) -> (Vec<MessageId>, bool, bool) {
        let host = &Host::parse("localhost").unwrap();
        let page = get_by_text_channel(
            &mut pool.acquire().await.unwrap(),
            host,
            channel.into(),
            cursor,
            limit,
        )
        .await
        .unwrap();
        (
            page.messages.iter().map(|m| m.id).collect(),
            page.has_more_before,
            page.has_more_after,
        )
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn pages_cover_a_channel_newest_first_without_gaps() {
        use MessagePageCursor::*;
        use MessagePagePosition::*;
        let pool = test_pool().await;
        let host = &Host::parse("localhost").unwrap();
        let (channel, e) = paged_channel(&pool).await;

        // Back from the newest. A limit of 3 ends the first page between the
        // messages that share a time.
        assert_eq!(
            page_of(&pool, channel, None, 3).await,
            (e[..3].to_vec(), true, false)
        );
        assert_eq!(
            page_of(&pool, channel, Some(Before(Message(e[2]))), 3).await,
            (e[3..].to_vec(), false, true)
        );
        // A page that ends exactly at the oldest message has no more.
        assert_eq!(
            page_of(&pool, channel, None, 5).await,
            (e.clone(), false, false)
        );
        // Forward from the oldest, back to the newest.
        assert_eq!(
            page_of(&pool, channel, Some(After(Message(e[4]))), 1).await,
            (e[3..4].to_vec(), true, true)
        );
        assert_eq!(
            page_of(&pool, channel, Some(After(Message(e[3]))), 2).await,
            (e[1..3].to_vec(), true, true)
        );
        assert_eq!(
            page_of(&pool, channel, Some(After(Message(e[1]))), 2).await,
            (e[..1].to_vec(), true, false)
        );
        // Empty pages past either end still have the cursor message.
        assert_eq!(
            page_of(&pool, channel, Some(After(Message(e[0]))), 2).await,
            (vec![], true, false)
        );
        assert_eq!(
            page_of(&pool, channel, Some(Before(Message(e[4]))), 2).await,
            (vec![], false, true)
        );
        // Around a message, older messages get the smaller half of the rest,
        // and a short side isn't filled from the other.
        assert_eq!(
            page_of(&pool, channel, Some(Around(Message(e[2]))), 3).await,
            (e[1..4].to_vec(), true, true)
        );
        assert_eq!(
            page_of(&pool, channel, Some(Around(Message(e[2]))), 4).await,
            (e[..4].to_vec(), true, false)
        );
        assert_eq!(
            page_of(&pool, channel, Some(Around(Message(e[0]))), 5).await,
            (e[..3].to_vec(), true, false)
        );
        assert_eq!(
            page_of(&pool, channel, Some(Around(Message(e[4]))), 1).await,
            (e[4..].to_vec(), false, true)
        );

        // A cursor message in another channel is refused.
        let other: Uuid = sqlx::query_scalar(
            "INSERT INTO text_channels DEFAULT VALUES RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        for cursor in [
            Before(Message(e[0])),
            After(Message(e[0])),
            Around(Message(e[0])),
        ] {
            assert!(matches!(
                get_by_text_channel(
                    &mut pool.acquire().await.unwrap(),
                    host,
                    other.into(),
                    Some(cursor),
                    2
                )
                .await,
                Err(ApiError::BadRequest(_))
            ));
        }
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn time_cursors_split_a_channel_at_a_time() {
        use MessagePageCursor::*;
        use MessagePagePosition::*;
        let pool = test_pool().await;
        let (channel, e) = paged_channel(&pool).await;
        let at = |seconds: i64| {
            // 2026-01-01, when the messages start
            Time(
                OffsetDateTime::from_unix_timestamp(1767225600 + seconds)
                    .unwrap(),
            )
        };

        // Messages sent at the time are after it, even ones that share it.
        assert_eq!(
            page_of(&pool, channel, Some(Before(at(1))), 5).await,
            (e[4..].to_vec(), false, true)
        );
        assert_eq!(
            page_of(&pool, channel, Some(After(at(1))), 2).await,
            (e[2..4].to_vec(), true, true)
        );
        // Around a time, older messages get the smaller half, and a short
        // side isn't filled from the other.
        assert_eq!(
            page_of(&pool, channel, Some(Around(at(1))), 4).await,
            (e[2..].to_vec(), false, true)
        );
        assert_eq!(
            page_of(&pool, channel, Some(Around(at(2))), 3).await,
            (e[..3].to_vec(), true, false)
        );
        // Past either end, there's only more the other way.
        assert_eq!(
            page_of(&pool, channel, Some(After(at(4))), 2).await,
            (vec![], true, false)
        );
        assert_eq!(
            page_of(&pool, channel, Some(Before(at(0))), 2).await,
            (vec![], false, true)
        );
        sqlx::query("ROLLBACK").execute(&pool).await.unwrap();
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn replies_preview_the_original_as_it_is_now() {
        let pool = test_pool().await;
        let host = &Host::parse("localhost").unwrap();
        let author = UserRef::new("reply-preview-author".into(), host.clone());
        sqlx::query("INSERT INTO users (name, host) VALUES ($1, $2)")
            .bind(&author.name)
            .bind(author.host.as_str())
            .execute(&pool)
            .await
            .unwrap();
        let channel: TextChannelId = sqlx::query_scalar::<_, Uuid>(
            "INSERT INTO text_channels DEFAULT VALUES RETURNING id",
        )
        .fetch_one(&pool)
        .await
        .unwrap()
        .into();
        let new_message = |body: &str, reply_to| NewMessage {
            author: author.clone(),
            body: body.into(),
            reply_to,
            metadata: None,
            attachments: Vec::new(),
            idempotency_key: None,
            profile_id: None,
            displayed_created_at: None,
        };
        let edit = |body: &str, message: &Message| MessageUpdate {
            body: Some(body.into()),
            metadata: None,
            attachments: None,
            expected_updated_at: message.updated_at,
        };
        let preview_body = |message: &Message| {
            message
                .reply_preview
                .as_ref()
                .unwrap()
                .content
                .body()
                .map(String::from)
        };
        let at = |seconds| {
            OffsetDateTime::UNIX_EPOCH + time::Duration::seconds(seconds)
        };
        let mut conn = pool.acquire().await.unwrap();

        let original = insert(
            &mut conn,
            host,
            MessageId::new(),
            channel,
            &new_message("Does 5 PM work?", None),
            at(1),
        )
        .await
        .unwrap();
        assert_eq!(original.reply_preview, None);
        let reply = insert(
            &mut conn,
            host,
            MessageId::new(),
            channel,
            &new_message("Sure", Some(original.id)),
            at(2),
        )
        .await
        .unwrap();
        assert_eq!(
            reply
                .reply_preview
                .as_ref()
                .unwrap()
                .author
                .as_ref()
                .unwrap()
                .name,
            author.name
        );
        assert_eq!(preview_body(&reply).unwrap(), "Does 5 PM work?");

        // Edits to the original show, including in an edited reply.
        let edited = edit("Does 6 PM work?", &original);
        update(&mut conn, host, channel, original.id, &edited, at(3))
            .await
            .unwrap();
        let reply = update(
            &mut conn,
            host,
            channel,
            reply.id,
            &edit("Sure!", &reply),
            at(4),
        )
        .await
        .unwrap();
        assert_eq!(preview_body(&reply).unwrap(), "Does 6 PM work?");

        // So do deletions, without the original's text.
        delete(&mut conn, host, channel, original.id, at(5))
            .await
            .unwrap();
        let deleted_reply = delete(&mut conn, host, channel, reply.id, at(6))
            .await
            .unwrap();
        assert!(matches!(
            deleted_reply.reply_preview.unwrap().content,
            MessageContent::Deleted { deleted_at, .. } if deleted_at == at(5)
        ));
        drop(conn);
        let page = get_by_text_channel(
            &mut pool.acquire().await.unwrap(),
            host,
            channel,
            None,
            10,
        )
        .await
        .unwrap();
        assert_eq!(page.messages[0].id, reply.id);
        assert_eq!(preview_body(&page.messages[0]), None);
        assert_eq!(
            get_by_id(&pool, host, reply.id)
                .await
                .unwrap()
                .reply_preview,
            page.messages[0].reply_preview
        );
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
