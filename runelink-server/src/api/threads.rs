use axum::{
    extract::{Json, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use log::debug;
use runelink_types::{
    channel::ServerChannelRef,
    server::ServerRef,
    thread::{
        NewServerThread, ServerThreadPageQuery, ServerThreadRef,
        ServerThreadUpdate,
    },
};

use crate::{
    auth::{Principal, authorize},
    error::ApiResult,
    ops,
    state::AppState,
};

/// POST /channels/{host}/{id}/threads
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(channel_ref): Path<ServerChannelRef>,
    Json(new_thread): Json<NewServerThread>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "POST /channels/{}/{}/threads\nnew_thread = {:#?}",
        channel_ref.host, channel_ref.id, new_thread
    );
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::threads::auth::create(&state, &channel_ref).await?,
    )
    .await?;
    let created =
        ops::threads::create(&state, &session, &channel_ref, &new_thread)
            .await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// GET /channels/{host}/{id}/threads
pub async fn get_by_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(channel_ref): Path<ServerChannelRef>,
    Query(page): Query<ServerThreadPageQuery>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "GET /channels/{}/{}/threads",
        channel_ref.host, channel_ref.id
    );
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::channels::auth::get_by_id(&state, &channel_ref).await?,
    )
    .await?;
    let page = ops::threads::get_by_channel(
        &state,
        &session,
        &channel_ref,
        &page,
        None,
    )
    .await?;
    Ok((StatusCode::OK, Json(page)))
}

/// GET /servers/{host}/{id}/threads
pub async fn get_by_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_ref): Path<ServerRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /servers/{}/{}/threads", server_ref.host, server_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::threads::auth::get_by_server(&server_ref),
    )
    .await?;
    let threads =
        ops::threads::get_by_server(&state, &session, &server_ref).await?;
    Ok((StatusCode::OK, Json(threads)))
}

/// GET /threads/{host}/{id}
pub async fn get_by_id(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_ref): Path<ServerThreadRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /threads/{}/{}", thread_ref.host, thread_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::threads::auth::get_by_id(&state, &thread_ref).await?,
    )
    .await?;
    let thread = ops::threads::get_by_id(&state, &session, &thread_ref).await?;
    Ok((StatusCode::OK, Json(thread)))
}

/// PATCH /threads/{host}/{id}
pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_ref): Path<ServerThreadRef>,
    Json(update): Json<ServerThreadUpdate>,
) -> ApiResult<impl IntoResponse> {
    debug!("PATCH /threads/{}/{}", thread_ref.host, thread_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::threads::auth::update(&state, &thread_ref).await?,
    )
    .await?;
    let thread =
        ops::threads::update(&state, &session, &thread_ref, &update).await?;
    Ok((StatusCode::OK, Json(thread)))
}

/// DELETE /threads/{host}/{id}
pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_ref): Path<ServerThreadRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("DELETE /threads/{}/{}", thread_ref.host, thread_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::threads::auth::delete(&state, &thread_ref).await?,
    )
    .await?;
    ops::threads::delete(&state, &session, &thread_ref).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /threads/{host}/{id}/join
pub async fn join(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_ref): Path<ServerThreadRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /threads/{}/{}/join", thread_ref.host, thread_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::threads::auth::join(&state, &thread_ref).await?,
    )
    .await?;
    ops::threads::join(&state, &session, &thread_ref).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /threads/{host}/{id}/leave
pub async fn leave(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_ref): Path<ServerThreadRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /threads/{}/{}/leave", thread_ref.host, thread_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::threads::auth::leave(),
    )
    .await?;
    ops::threads::leave(&state, &session, &thread_ref).await?;
    Ok(StatusCode::NO_CONTENT)
}
