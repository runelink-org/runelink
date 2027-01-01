use axum::{
    extract::{Json, Path, Query, State},
    http::HeaderMap,
    response::IntoResponse,
};
use log::debug;
use runelink_types::{
    host::Host,
    message::{MessageId, MessageRef},
    reaction::ReactionUsersQuery,
    user::UserRef,
};
use serde::Deserialize;

use crate::{
    auth::{Principal, authorize},
    error::{ApiError, ApiResult},
    ops,
    state::AppState,
};

/// A [`ReactionUsersQuery`] with the user as `name@host`.
#[derive(Debug, Deserialize)]
pub struct UsersQuery {
    after: Option<String>,
    limit: Option<u32>,
}

/// GET /messages/{host}/{id}/reactions/{emoji}?after={name@host}&limit={limit}
pub async fn get_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((host, id, emoji)): Path<(Host, MessageId, String)>,
    Query(query): Query<UsersQuery>,
) -> ApiResult<impl IntoResponse> {
    debug!("Getting who reacted to {host}/{id}");
    let message_ref = MessageRef::new(host, id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::messages::auth::get_by_id(&state, &message_ref).await?,
    )
    .await?;
    let after = query
        .after
        .map(|user| user.parse::<UserRef>())
        .transpose()
        .map_err(|error| {
            ApiError::BadRequest(format!("Invalid `after`: {error}"))
        })?;
    let page = ReactionUsersQuery {
        after,
        limit: query.limit,
    };
    let users =
        ops::reactions::get_users(&state, &session, &message_ref, emoji, page)
            .await?;
    Ok(Json(users))
}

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
    debug!("Setting a reaction to {host}/{id} to {reacted}");
    let principal = Principal::from_client_headers(&headers, &state).await?;
    let message_ref = MessageRef::new(host, id);
    let target = ops::messages::locate(&state, &message_ref).await?;
    let requirement = ops::reactions::auth::set(&target);
    let session = authorize(&state, principal, requirement).await?;
    let reactions =
        ops::reactions::set(&state, &session, target, emoji, reacted).await?;
    Ok(Json(reactions))
}
