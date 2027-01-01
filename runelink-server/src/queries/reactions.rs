//! Reactions to messages of this host.

use std::collections::HashMap;

use runelink_types::{
    channel::TextChannelId,
    host::Host,
    message::{Message, MessageId},
    reaction::{
        MAX_MESSAGE_EMOJI, MessageReactions, ReactionChange, ReactionCount,
        ReactionUsersPage,
    },
    user::{User, UserRef, UserRole},
};
use sqlx::{PgConnection, PgExecutor};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::error::{ApiError, ApiResult};

/// Add or remove a user's reaction. Returns whether that changed anything.
/// `now` is the time of the change, chosen by the caller.
pub async fn set(
    conn: &mut PgConnection,
    text_channel_id: TextChannelId,
    message_id: MessageId,
    change: &ReactionChange,
    now: OffsetDateTime,
) -> ApiResult<bool> {
    let ReactionChange {
        user_ref,
        emoji,
        reacted,
    } = change;
    let is_deleted = sqlx::query_scalar!(
        r#"
        SELECT deleted_at IS NOT NULL AS "is_deleted!"
        FROM messages
        WHERE id = $1 AND text_channel_id = $2;
        "#,
        message_id.as_uuid(),
        text_channel_id.as_uuid(),
    )
    .fetch_one(&mut *conn)
    .await?;
    if is_deleted {
        return Err(ApiError::Conflict("Message was deleted".into()));
    }
    let result = if *reacted {
        let other_emoji = sqlx::query_scalar!(
            r#"
            SELECT count(DISTINCT emoji) AS "count!"
            FROM message_reactions
            WHERE message_id = $1 AND emoji <> $2;
            "#,
            message_id.as_uuid(),
            emoji,
        )
        .fetch_one(&mut *conn)
        .await?;
        if other_emoji >= i64::from(MAX_MESSAGE_EMOJI) {
            return Err(ApiError::Conflict(format!(
                "A message can have at most {MAX_MESSAGE_EMOJI} different \
                 emoji"
            )));
        }
        sqlx::query!(
            r#"
            INSERT INTO message_reactions (
                message_id, emoji, user_name, user_host, created_at
            )
            VALUES ($1, $2, $3, $4, $5)
            ON CONFLICT DO NOTHING;
            "#,
            message_id.as_uuid(),
            emoji,
            user_ref.name,
            user_ref.host.as_str(),
            now,
        )
        .execute(&mut *conn)
        .await?
    } else {
        sqlx::query!(
            r#"
            DELETE FROM message_reactions
            WHERE message_id = $1 AND emoji = $2
                AND user_name = $3 AND user_host = $4;
            "#,
            message_id.as_uuid(),
            emoji,
            user_ref.name,
            user_ref.host.as_str(),
        )
        .execute(&mut *conn)
        .await?
    };
    if result.rows_affected() == 0 {
        return Ok(false);
    }
    // Always later, even if the clock stepped back
    sqlx::query!(
        r#"
        UPDATE messages
        SET reactions_updated_at = GREATEST(
            $2, reactions_updated_at + INTERVAL '1 microsecond'
        )
        WHERE id = $1;
        "#,
        message_id.as_uuid(),
        now,
    )
    .execute(conn)
    .await?;
    Ok(true)
}

/// Get the reactions to those of the messages that ever had any, with the
/// `user`'s own, if given.
pub async fn get(
    conn: &mut PgConnection,
    message_ids: &[Uuid],
    user: Option<&UserRef>,
) -> ApiResult<HashMap<MessageId, MessageReactions>> {
    let rows = sqlx::query!(
        r#"
        SELECT m.id AS "message_id: MessageId",
            m.reactions_updated_at AS "updated_at!",
            r.emoji AS "emoji?", r.count AS "count?", r.is_own AS "is_own?"
        FROM messages m
        LEFT JOIN LATERAL (
            SELECT emoji, count(*) AS count,
                bool_or(user_name = $2 AND user_host = $3) AS is_own,
                min(created_at) AS first_created_at
            FROM message_reactions
            WHERE message_id = m.id
            GROUP BY emoji
        ) r ON TRUE
        WHERE m.id = ANY($1) AND m.reactions_updated_at IS NOT NULL
        ORDER BY r.first_created_at, r.emoji;
        "#,
        message_ids,
        user.map(|user_ref| user_ref.name.as_str()),
        user.map(|user_ref| user_ref.host.as_str()),
    )
    .fetch_all(conn)
    .await?;
    let mut messages = HashMap::new();
    for row in rows {
        let reactions =
            messages.entry(row.message_id).or_insert(MessageReactions {
                counts: Vec::new(),
                own: Vec::new(),
                updated_at: row.updated_at,
            });
        let Some((emoji, count)) = row.emoji.zip(row.count) else {
            continue;
        };
        if row.is_own == Some(true) {
            reactions.own.push(emoji.clone());
        }
        reactions.counts.push(ReactionCount {
            emoji,
            count: u32::try_from(count).unwrap_or(u32::MAX),
        });
    }
    Ok(messages)
}

/// Get up to `limit` of the users who reacted to a message with an emoji, in
/// the order of their names, after the given one.
pub async fn get_users(
    executor: impl PgExecutor<'_>,
    message_id: MessageId,
    emoji: &str,
    after: Option<&UserRef>,
    limit: u32,
) -> ApiResult<ReactionUsersPage> {
    // One more than the limit tells whether another page follows
    let mut users = sqlx::query_as!(
        User,
        r#"
        SELECT u.name, u.host AS "host: Host", u.display_name,
            u.role AS "role: UserRole", u.created_at, u.updated_at,
            u.synced_at
        FROM message_reactions r
        JOIN users u ON u.name = r.user_name AND u.host = r.user_host
        WHERE r.message_id = $1 AND r.emoji = $2
            AND (r.user_name, r.user_host) > ($3, $4)
        ORDER BY r.user_name, r.user_host
        LIMIT $5;
        "#,
        message_id.as_uuid(),
        emoji,
        // Everyone is after an empty name
        after.map_or("", |user_ref| &user_ref.name),
        after.map_or("", |user_ref| user_ref.host.as_str()),
        i64::from(limit) + 1,
    )
    .fetch_all(executor)
    .await?;
    let limit = limit as usize;
    let has_more = users.len() > limit;
    users.truncate(limit);
    Ok(ReactionUsersPage {
        next: users.last().filter(|_| has_more).map(User::as_ref),
        users,
    })
}

/// Add the reactions to messages that a user asked for.
pub async fn fill(
    conn: &mut PgConnection,
    user: Option<&UserRef>,
    messages: &mut [Message],
) -> ApiResult<()> {
    let ids: Vec<_> = messages.iter().map(|m| m.id.as_uuid()).collect();
    let mut reactions = get(conn, &ids, user).await?;
    for message in messages {
        message.reactions = reactions.remove(&message.id);
    }
    Ok(())
}
