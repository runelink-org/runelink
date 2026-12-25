use axum::{
    extract::{Json, Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use log::debug;
use runelink_types::{channel::TextChannelRef, message::MessageRef};

use crate::{
    auth::{Principal, authorize},
    error::ApiResult,
    ops,
    state::AppState,
};

/// GET /read_positions
pub async fn get_all(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /read_positions");
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::read_positions::auth::get(),
    )
    .await?;
    let summaries = ops::read_positions::get_all(&state, &session).await?;
    Ok((StatusCode::OK, Json(summaries)))
}

/// GET /text_channels/{host}/{id}/read_position
pub async fn get_by_text_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(text_channel_ref): Path<TextChannelRef>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "GET /text_channels/{}/{}/read_position",
        text_channel_ref.host, text_channel_ref.id
    );
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::read_positions::auth::get(),
    )
    .await?;
    let summary = ops::read_positions::get_by_text_channel(
        &state,
        &session,
        &text_channel_ref,
    )
    .await?;
    Ok((StatusCode::OK, Json(summary)))
}

/// POST /messages/{host}/{id}/read
///
/// The reply leaves out the marks after the position if it moved.
pub async fn set(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(message_ref): Path<MessageRef>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "POST /messages/{}/{}/read",
        message_ref.host, message_ref.id
    );
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::read_positions::auth::set(&state, &message_ref).await?,
    )
    .await?;
    let position =
        ops::read_positions::set(&state, &session, &message_ref).await?;
    Ok((StatusCode::OK, Json(position)))
}

/// POST /messages/{host}/{id}/read_mark
pub async fn mark(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(message_ref): Path<MessageRef>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "POST /messages/{}/{}/read_mark",
        message_ref.host, message_ref.id
    );
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::read_positions::auth::set(&state, &message_ref).await?,
    )
    .await?;
    let position =
        ops::read_positions::mark(&state, &session, &message_ref).await?;
    Ok((StatusCode::OK, Json(position)))
}
