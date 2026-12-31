use runelink_types::{
    channel::{
        NewServerChannel, ServerChannel, ServerChannelContent, ServerChannelId,
        ServerChannelKind, TextChannelId, TextChannelOwner, VoiceChannelId,
    },
    document::{Document, DocumentUpdate, MAX_DOCUMENT_BYTES},
    host::Host,
    server::ServerId,
    user::UserRef,
};
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

use crate::{
    calls::VoiceChannelLocation,
    db::DbPool,
    error::{ApiError, ApiResult},
};

// Nullable database columns are confined to this boundary.
#[derive(sqlx::FromRow)]
struct ServerChannelRow {
    id: Uuid,
    server_id: Uuid,
    kind: String,
    title: String,
    description: Option<String>,
    metadata: Option<serde_json::Value>,
    text_channel_id: Option<Uuid>,
    voice_channel_id: Option<Uuid>,
    parent_channel_id: Option<Uuid>,
    position: i32,
    created_at: time::OffsetDateTime,
    updated_at: time::OffsetDateTime,
}

impl ServerChannelRow {
    fn into_channel(self, host: &Host) -> ApiResult<ServerChannel> {
        let content = match (
            self.kind.as_str(),
            self.text_channel_id,
            self.voice_channel_id,
        ) {
            ("text", Some(id), None) => ServerChannelContent::Text {
                text_channel_id: id.into(),
            },
            ("category", None, None) => ServerChannelContent::Category,
            ("document", None, None) => ServerChannelContent::Document,
            ("forum", Some(id), None) => ServerChannelContent::Forum {
                text_channel_id: id.into(),
            },
            ("voice", None, Some(id)) => ServerChannelContent::Voice {
                voice_channel_id: id.into(),
            },
            _ => {
                return Err(ApiError::Internal(format!(
                    "Invalid channel content for {}",
                    self.id
                )));
            }
        };
        Ok(ServerChannel {
            id: self.id.into(),
            host: host.clone(),
            server_id: self.server_id.into(),
            content,
            title: self.title,
            description: self.description,
            metadata: match self.metadata {
                None => None,
                Some(serde_json::Value::Object(metadata)) => Some(metadata),
                _ => {
                    return Err(ApiError::Internal(
                        "Invalid channel metadata".into(),
                    ));
                }
            },
            parent_channel_id: self.parent_channel_id.map(Into::into),
            position: self.position,
            created_at: self.created_at,
            updated_at: self.updated_at,
        })
    }
}

/// Insert a server channel after its siblings, along with the text channel,
/// voice channel, or empty document it holds, if any, and its asset store.
pub async fn insert(
    conn: &mut PgConnection,
    host: &Host,
    server_id: ServerId,
    new_channel: &NewServerChannel,
) -> ApiResult<ServerChannel> {
    if let Some(metadata) = &new_channel.metadata {
        runelink_types::metadata::validate_metadata(metadata)
            .map_err(ApiError::BadRequest)?;
    }
    let (text_channel_id, voice_channel_id) = match new_channel.kind {
        ServerChannelKind::Text | ServerChannelKind::Forum => {
            let id = sqlx::query_scalar!(
                "INSERT INTO text_channels DEFAULT VALUES RETURNING id;"
            )
            .fetch_one(&mut *conn)
            .await?;
            (Some(id), None)
        }
        ServerChannelKind::Voice => {
            let id = sqlx::query_scalar!(
                "INSERT INTO voice_channels DEFAULT VALUES RETURNING id;"
            )
            .fetch_one(&mut *conn)
            .await?;
            (None, Some(id))
        }
        ServerChannelKind::Category | ServerChannelKind::Document => {
            (None, None)
        }
    };
    let channel = sqlx::query_as!(
        ServerChannelRow,
        r#"
        INSERT INTO server_channels (
            server_id, kind, title, description, text_channel_id,
            parent_channel_id, position, metadata, voice_channel_id
        )
        VALUES ($1, $2, $3, $4, $5, $6, (
            SELECT COALESCE(MAX(position) + 1, 0)
            FROM server_channels
            WHERE server_id = $1
                AND parent_channel_id IS NOT DISTINCT FROM $6
        ), $7, $8)
        RETURNING *;
        "#,
        server_id.as_uuid(),
        new_channel.kind as ServerChannelKind,
        new_channel.title,
        new_channel.description,
        text_channel_id,
        new_channel.parent_channel_id.map(|id| id.as_uuid()),
        new_channel.metadata.as_ref().map(sqlx::types::Json) as _,
        voice_channel_id,
    )
    .fetch_one(&mut *conn)
    .await?;
    if new_channel.kind != ServerChannelKind::Category {
        sqlx::query!(
            "INSERT INTO asset_stores (server_channel_id) VALUES ($1);",
            channel.id,
        )
        .execute(&mut *conn)
        .await?;
    }
    if new_channel.kind == ServerChannelKind::Document {
        sqlx::query!(
            "INSERT INTO documents (channel_id, body) VALUES ($1, '');",
            channel.id,
        )
        .execute(conn)
        .await?;
    }
    channel.into_channel(host)
}

pub async fn get_document(
    executor: impl PgExecutor<'_>,
    channel_id: ServerChannelId,
) -> ApiResult<Document> {
    let document = sqlx::query_as!(
        Document,
        "SELECT body, updated_at FROM documents WHERE channel_id = $1;",
        channel_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    Ok(document)
}

/// Replace a document's text, returning it with its channel, which changes as
/// well.
pub async fn update_document(
    conn: &mut PgConnection,
    host: &Host,
    server_id: ServerId,
    channel_id: ServerChannelId,
    update: &DocumentUpdate,
) -> ApiResult<(Document, ServerChannel)> {
    if update.body.len() > MAX_DOCUMENT_BYTES {
        return Err(ApiError::BadRequest(format!(
            "A document must be at most {MAX_DOCUMENT_BYTES} bytes"
        )));
    }
    let channel = sqlx::query_as!(
        ServerChannelRow,
        r#"
        UPDATE server_channels SET updated_at = NOW()
        WHERE id = $1 AND server_id = $2 AND kind = 'document'
        RETURNING *;
        "#,
        channel_id.as_uuid(),
        server_id.as_uuid(),
    )
    .fetch_one(&mut *conn)
    .await?
    .into_channel(host)?;
    // A save that is retried finds its own text, and changes nothing
    let document = sqlx::query_as!(
        Document,
        r#"
        UPDATE documents
        SET body = $2,
            updated_at = CASE WHEN body = $2 THEN updated_at ELSE NOW() END
        WHERE channel_id = $1 AND (updated_at = $3 OR body = $2)
        RETURNING body, updated_at;
        "#,
        channel_id.as_uuid(),
        update.body,
        update.expected_updated_at,
    )
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| {
        ApiError::Conflict("Resource changed. Reload it before saving.".into())
    })?;
    Ok((document, channel))
}

pub async fn get_by_id(
    executor: impl PgExecutor<'_>,
    host: &Host,
    channel_id: ServerChannelId,
) -> ApiResult<ServerChannel> {
    let channel = sqlx::query_as!(
        ServerChannelRow,
        r#"
        SELECT * FROM server_channels
        WHERE id = $1;
        "#,
        channel_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    channel.into_channel(host)
}

/// Get the server that owns a server channel.
pub async fn get_server_id(
    executor: impl PgExecutor<'_>,
    channel_id: ServerChannelId,
) -> ApiResult<ServerId> {
    let server_id = sqlx::query_scalar!(
        "SELECT server_id FROM server_channels WHERE id = $1;",
        channel_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    Ok(server_id.into())
}

/// Find a voice channel, if a user is a member of its server.
pub async fn find_voice_channel_for_member(
    executor: impl PgExecutor<'_>,
    voice_channel_id: VoiceChannelId,
    user_ref: &UserRef,
) -> ApiResult<Option<VoiceChannelLocation>> {
    let row = sqlx::query!(
        r#"
        SELECT c.id, c.server_id
        FROM server_channels c
        JOIN server_users m ON m.server_id = c.server_id
        WHERE c.voice_channel_id = $1
            AND m.user_name = $2 AND m.user_host = $3
        "#,
        voice_channel_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_optional(executor)
    .await?;
    Ok(row.map(|row| VoiceChannelLocation {
        server_id: row.server_id.into(),
        channel_id: row.id.into(),
        voice_channel_id,
    }))
}

/// Get what owns a text channel: the server of a server channel or thread, or
/// a DM channel.
pub async fn get_owner_by_text_channel(
    pool: &DbPool,
    text_channel_id: TextChannelId,
) -> ApiResult<TextChannelOwner> {
    let row = sqlx::query!(
        r#"
        SELECT
            COALESCE(
                (SELECT server_id FROM server_channels
                    WHERE text_channel_id = $1),
                (SELECT server_id FROM server_threads
                    WHERE text_channel_id = $1)
            ) AS server_id,
            (SELECT id FROM dm_channels WHERE text_channel_id = $1)
                AS dm_channel_id
        "#,
        text_channel_id.as_uuid(),
    )
    .fetch_one(pool)
    .await?;
    owner(row.server_id, row.dm_channel_id)
}

/// A text channel's owner, from the IDs of the server or DM channel that owns
/// it, if any.
pub(super) fn owner(
    server_id: Option<Uuid>,
    dm_channel_id: Option<Uuid>,
) -> ApiResult<TextChannelOwner> {
    match (server_id, dm_channel_id) {
        (Some(server_id), _) => Ok(TextChannelOwner::Server(server_id.into())),
        (None, Some(dm_channel_id)) => {
            Ok(TextChannelOwner::DmChannel(dm_channel_id.into()))
        }
        (None, None) => Err(ApiError::NotFound),
    }
}

/// An owner's ID in the column for its kind, the reverse of [`owner`].
pub(super) fn owner_ids(
    owner: TextChannelOwner,
) -> (Option<Uuid>, Option<Uuid>) {
    match owner {
        TextChannelOwner::Server(id) => (Some(id.as_uuid()), None),
        TextChannelOwner::DmChannel(id) => (None, Some(id.as_uuid())),
    }
}

/// The servers and DM channels that own the given text channels, leaving out
/// text channels that don't exist.
pub async fn get_owners_by_text_channels(
    executor: impl PgExecutor<'_>,
    text_channel_ids: &[TextChannelId],
) -> ApiResult<Vec<(TextChannelId, TextChannelOwner)>> {
    let ids = text_channel_ids
        .iter()
        .map(TextChannelId::as_uuid)
        .collect::<Vec<_>>();
    let rows = sqlx::query!(
        r#"
        SELECT
            text_channel_id AS "text_channel_id!",
            server_id AS "server_id?",
            NULL::UUID AS "dm_channel_id?"
        FROM server_channels
        WHERE text_channel_id = ANY($1)
        UNION ALL
        SELECT text_channel_id, server_id, NULL
        FROM server_threads
        WHERE text_channel_id = ANY($1)
        UNION ALL
        SELECT text_channel_id, NULL, id
        FROM dm_channels
        WHERE text_channel_id = ANY($1)
        "#,
        &ids,
    )
    .fetch_all(executor)
    .await?;
    rows.into_iter()
        .map(|row| {
            let owner = owner(row.server_id, row.dm_channel_id)?;
            Ok((row.text_channel_id.into(), owner))
        })
        .collect()
}

/// List all channels, optionally restricted to one server.
pub async fn list(
    executor: impl PgExecutor<'_>,
    host: &Host,
    server_ids: Option<&[ServerId]>,
) -> ApiResult<Vec<ServerChannel>> {
    let server_ids =
        server_ids.map(|ids| Vec::from_iter(ids.iter().map(ServerId::as_uuid)));
    let channels = sqlx::query_as!(
        ServerChannelRow,
        r#"
        SELECT * FROM server_channels
        WHERE $1::UUID[] IS NULL OR server_id = ANY($1)
        ORDER BY server_id, position, id;
        "#,
        server_ids.as_deref(),
    )
    .fetch_all(executor)
    .await?;
    channels
        .into_iter()
        .map(|row| row.into_channel(host))
        .collect()
}

/// Store the parent and position of each channel.
pub async fn update_placements(
    conn: &mut PgConnection,
    host: &Host,
    channels: &[ServerChannel],
) -> ApiResult<Vec<ServerChannel>> {
    let ids: Vec<Uuid> = channels.iter().map(|c| c.id.as_uuid()).collect();
    let parent_ids: Vec<Option<Uuid>> = channels
        .iter()
        .map(|c| c.parent_channel_id.map(|id| id.as_uuid()))
        .collect();
    let positions: Vec<i32> = channels.iter().map(|c| c.position).collect();
    let channels = sqlx::query_as!(
        ServerChannelRow,
        r#"
        UPDATE server_channels sc
        SET parent_channel_id = p.parent_channel_id, position = p.position
        FROM UNNEST($1::UUID[], $2::UUID[], $3::INTEGER[])
            AS p (id, parent_channel_id, position)
        WHERE sc.id = p.id
        RETURNING sc.*;
        "#,
        &ids,
        &parent_ids as &[Option<Uuid>],
        &positions,
    )
    .fetch_all(conn)
    .await?;
    channels
        .into_iter()
        .map(|row| row.into_channel(host))
        .collect()
}

pub async fn has_children(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    channel_id: ServerChannelId,
) -> ApiResult<bool> {
    let has_children = sqlx::query_scalar!(
        r#"
        SELECT EXISTS (
            SELECT 1 FROM server_channels
            WHERE server_id = $1 AND parent_channel_id = $2
        ) AS "exists!";
        "#,
        server_id.as_uuid(),
        channel_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    Ok(has_children)
}

/// Delete a server channel, returning the text channel it owned, if any. The
/// text channel and its messages are deleted by a database trigger.
pub async fn delete(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
    channel_id: ServerChannelId,
) -> ApiResult<Option<TextChannelId>> {
    let text_channel_id = sqlx::query_scalar!(
        r#"
        DELETE FROM server_channels WHERE id = $1 AND server_id = $2
        RETURNING text_channel_id;
        "#,
        channel_id.as_uuid(),
        server_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    Ok(text_channel_id.map(Into::into))
}

/// The text channels in a server, its threads' included.
pub async fn get_text_channel_ids(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
) -> ApiResult<Vec<TextChannelId>> {
    let ids = sqlx::query_scalar!(
        r#"
        SELECT text_channel_id AS "text_channel_id!" FROM server_channels
        WHERE server_id = $1 AND text_channel_id IS NOT NULL
        UNION ALL
        SELECT text_channel_id FROM server_threads WHERE server_id = $1;
        "#,
        server_id.as_uuid(),
    )
    .fetch_all(executor)
    .await?;
    Ok(ids.into_iter().map(Into::into).collect())
}

/// The text channels of a server's forums.
pub async fn get_forum_text_channel_ids(
    executor: impl PgExecutor<'_>,
    server_id: ServerId,
) -> ApiResult<Vec<TextChannelId>> {
    let ids = sqlx::query_scalar!(
        r#"
        SELECT text_channel_id AS "text_channel_id!" FROM server_channels
        WHERE server_id = $1 AND kind = 'forum'
        "#,
        server_id.as_uuid(),
    )
    .fetch_all(executor)
    .await?;
    Ok(ids.into_iter().map(Into::into).collect())
}

pub async fn update(
    conn: &mut PgConnection,
    host: &Host,
    server_id: ServerId,
    channel_id: ServerChannelId,
    update: &runelink_types::channel::ServerChannelUpdate,
) -> ApiResult<ServerChannel> {
    if update
        .title
        .as_ref()
        .is_some_and(|title| title.trim().is_empty())
    {
        return Err(ApiError::BadRequest("Title cannot be empty".into()));
    }
    if let Some(Some(metadata)) = &update.metadata {
        runelink_types::metadata::validate_metadata(metadata)
            .map_err(ApiError::BadRequest)?;
    }
    let mut row = sqlx::query_as::<_, ServerChannelRow>(
        "SELECT * FROM server_channels WHERE id = $1 AND server_id = $2",
    )
    .bind(channel_id)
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
    let metadata = update
        .metadata
        .as_ref()
        .map(|value| value.clone().map(serde_json::Value::Object))
        .unwrap_or_else(|| row.metadata.clone());
    if title != &row.title
        || description != &row.description
        || metadata != row.metadata
    {
        row = sqlx::query_as::<_, ServerChannelRow>("UPDATE server_channels SET title = $2, description = $3, metadata = $4 WHERE id = $1 RETURNING *")
            .bind(channel_id).bind(title).bind(description).bind(metadata).fetch_one(&mut *conn).await?;
    }
    row.into_channel(host)
}
