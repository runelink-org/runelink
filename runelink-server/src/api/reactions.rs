use axum::{
    extract::{Json, Path, State},
    http::HeaderMap,
    response::IntoResponse,
};
use log::debug;
use runelink_types::{
    host::Host,
    message::{MessageId, MessageRef},
};

use super::authorize_client;
use crate::{error::ApiResult, ops, state::AppState};

/// PUT /messages/{host}/{id}/reactions/{emoji}
pub async fn create(
    state: State<AppState>,
    headers: HeaderMap,
    path: Path<(Host, MessageId, String)>,
) -> ApiResult<impl IntoResponse> {
    set(state, headers, path, true).await
}

/// DELETE /messages/{host}/{id}/reactions/{emoji}
pub async fn delete(
    state: State<AppState>,
    headers: HeaderMap,
    path: Path<(Host, MessageId, String)>,
) -> ApiResult<impl IntoResponse> {
    set(state, headers, path, false).await
}

async fn set(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((host, id, emoji)): Path<(Host, MessageId, String)>,
    reacted: bool,
) -> ApiResult<impl IntoResponse> {
    debug!("Setting reaction {emoji} to {host}/{id} to {reacted}");
    let message_ref = MessageRef::new(host, id);
    let target = ops::messages::locate(&state, &message_ref).await?;
    let requirement = ops::reactions::auth::set(&target);
    let session = authorize_client(&state, &headers, requirement).await?;
    let reactions =
        ops::reactions::set(&state, &session, target, emoji, reacted).await?;
    Ok(Json(reactions))
}
