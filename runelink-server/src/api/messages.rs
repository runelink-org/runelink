use axum::{
    extract::{Json, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use log::debug;
use runelink_types::{
    asset::WithAssetUrls,
    channel::TextChannelRef,
    message::{MessagePageQuery, MessageRef, NewMessage},
};

use crate::{
    auth::{Principal, authorize},
    error::ApiResult,
    ops,
    state::AppState,
};

/// Options for creating a message that aren't part of it.
#[derive(Debug, Default, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateQuery {
    /// Also moves the author's read position to the new message.
    #[serde(default)]
    mark_read: bool,
}

/// POST /text_channels/{host}/{id}/messages
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(text_channel_ref): Path<TextChannelRef>,
    Query(query): Query<CreateQuery>,
    Json(new_message): Json<NewMessage>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "POST /text_channels/{}/{}/messages\nnew_message = {:#?}",
        text_channel_ref.host, text_channel_ref.id, new_message
    );
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::messages::auth::create(
            &state,
            &text_channel_ref,
            &new_message.author,
        ),
    )
    .await?;
    let message = ops::messages::create(
        &state,
        &session,
        &text_channel_ref,
        &new_message,
    )
    .await?;
    ops::read_positions::mark_sent(
        &state,
        &session,
        &text_channel_ref,
        &message,
        query.mark_read,
    )
    .await;
    Ok((StatusCode::CREATED, Json(message)))
}

/// GET /text_channels/{host}/{id}/messages
pub async fn get_by_text_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(text_channel_ref): Path<TextChannelRef>,
    Query(page): Query<MessagePageQuery>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "GET /text_channels/{}/{}/messages\npage = {page:?}",
        text_channel_ref.host, text_channel_ref.id
    );
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::messages::auth::get_by_text_channel(&state, &text_channel_ref)
            .await?,
    )
    .await?;
    let messages = ops::messages::get_by_text_channel(
        &state,
        &session,
        &text_channel_ref,
        page,
    )
    .await?;
    let urls = ops::assets::urls_of_messages(
        &state,
        &session,
        &text_channel_ref.host,
        &messages.messages,
        None,
    )
    .await;
    Ok(Json(WithAssetUrls {
        content: messages,
        urls,
    }))
}

/// GET /messages/{host}/{id}
pub async fn get_by_id(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(message_ref): Path<MessageRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /messages/{}/{}", message_ref.host, message_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::messages::auth::get_by_id(&state, &message_ref).await?,
    )
    .await?;
    let message =
        ops::messages::get_by_id(&state, &session, &message_ref).await?;
    let urls = ops::assets::urls_of_messages(
        &state,
        &session,
        &message_ref.host,
        std::slice::from_ref(&message),
        None,
    )
    .await;
    Ok(Json(WithAssetUrls {
        content: message,
        urls,
    }))
}

/// DELETE /messages/{host}/{id}
pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(message_ref): Path<MessageRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("DELETE /messages/{}/{}", message_ref.host, message_ref.id);
    let principal = Principal::from_client_headers(&headers, &state).await?;
    let target = ops::messages::locate(&state, &message_ref).await?;
    let session =
        authorize(&state, principal, ops::messages::auth::delete(&target))
            .await?;
    let message = ops::messages::delete(&state, &session, target).await?;
    Ok((StatusCode::OK, Json(message)))
}

/// PATCH /messages/{host}/{id}
pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(message_ref): Path<MessageRef>,
    Json(update): Json<runelink_types::message::MessageUpdate>,
) -> ApiResult<impl IntoResponse> {
    let principal = Principal::from_client_headers(&headers, &state).await?;
    let target = ops::messages::locate(&state, &message_ref).await?;
    let session =
        authorize(&state, principal, ops::messages::auth::update(&target))
            .await?;
    let resource =
        ops::messages::update(&state, &session, &update, target).await?;
    Ok((StatusCode::OK, Json(resource)))
}

#[cfg(test)]
mod tests {
    use axum::extract::Query;
    use runelink_types::message::{
        MessageId, MessagePageCursor, MessagePagePosition, MessagePageQuery,
    };
    use time::OffsetDateTime;

    /// A host that doesn't know a cursor must refuse it rather than ignore it
    /// and return the newest messages.
    #[test]
    fn page_queries_reject_unknown_fields_and_extra_cursors() {
        let parse = |query: String| {
            Query::<MessagePageQuery>::try_from_uri(
                &format!("/messages?{query}").parse().unwrap(),
            )
            .map(|Query(page)| page)
        };
        let id = MessageId::new();
        assert_eq!(parse(String::new()).unwrap(), MessagePageQuery::default());
        assert_eq!(
            parse(format!("around={id}&limit=5")).unwrap(),
            MessagePageQuery {
                cursor: Some(MessagePageCursor::Around(
                    MessagePagePosition::Message(id)
                )),
                limit: Some(5),
            }
        );
        // An encoded offset, as the Rust client sends it
        assert_eq!(
            parse("after_time=2026-01-01T09%3A00%3A00%2B09%3A00".into())
                .unwrap(),
            MessagePageQuery {
                cursor: Some(MessagePageCursor::After(
                    MessagePagePosition::Time(
                        OffsetDateTime::from_unix_timestamp(1_767_225_600)
                            .unwrap()
                    )
                )),
                limit: None,
            }
        );
        for query in [
            format!("since={id}"),
            format!("after={id}&since={id}"),
            format!("before={id}&after={id}"),
            format!("before={id}&before_time=2026-01-01T00:00:00Z"),
            "before_time=9999-12-31T23%3A59%3A59-01%3A00".into(),
        ] {
            assert!(parse(query.clone()).is_err(), "{query}");
        }
    }
}
