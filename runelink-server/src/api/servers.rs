use axum::{
    extract::{Json, Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
};
use log::debug;
use runelink_types::{
    host::Host,
    server::{NewServer, ServerMove, ServerRef},
};
use serde::Deserialize;

use crate::{
    api::authorize_client,
    auth::{Principal, authorize},
    error::ApiResult,
    ops,
    state::AppState,
};

#[derive(Deserialize, Debug)]
pub struct ServerQueryParams {
    pub target_host: Option<Host>,
}

#[derive(Deserialize, Debug)]
pub struct PreviewQueryParams {
    pub invite_code: Option<String>,
}

/// POST /servers
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ServerQueryParams>,
    Json(new_server): Json<NewServer>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "POST /servers?target_host={:?}\nnew_server = {:#?}",
        params.target_host, new_server
    );
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::create(),
    )
    .await?;
    let server = ops::servers::create(
        &state,
        &session,
        &new_server,
        params.target_host.as_ref(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(server)))
}

/// GET /servers
pub async fn get_all(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ServerQueryParams>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /servers?target_host={:?}", params.target_host);
    let session = if headers.contains_key(header::AUTHORIZATION) {
        let requirement = ops::servers::auth::get_preview();
        Some(authorize_client(&state, &headers, requirement).await?)
    } else {
        None
    };
    let servers = ops::servers::get_all(
        &state,
        session.as_ref(),
        params.target_host.as_ref(),
    )
    .await?;
    Ok((StatusCode::OK, Json(servers)))
}

/// GET /servers/joined
pub async fn get_joined(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<ServerQueryParams>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /servers/joined?target_host={:?}", params.target_host);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::get_joined(),
    )
    .await?;
    let servers =
        ops::servers::get_joined(&state, &session, params.target_host.as_ref())
            .await?;
    Ok((StatusCode::OK, Json(servers)))
}

/// GET /servers/{host}/{id}
pub async fn get_by_id(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_ref): Path<ServerRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /servers/{}/{}", server_ref.host, server_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::look_up(&state, &server_ref).await?,
    )
    .await?;
    let server = ops::servers::get_by_id(&state, &session, &server_ref).await?;
    Ok((StatusCode::OK, Json(server)))
}

/// GET /servers/{host}/{id}/preview
pub async fn get_preview(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_ref): Path<ServerRef>,
    Query(params): Query<PreviewQueryParams>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /servers/{}/{}/preview", server_ref.host, server_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::get_preview(),
    )
    .await?;
    let server = ops::servers::get_preview(
        &state,
        &session,
        &server_ref,
        params.invite_code.as_deref(),
    )
    .await?;
    Ok((StatusCode::OK, Json(server)))
}

/// GET /servers/{host}/{id}/with_channels
pub async fn get_with_channels(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_ref): Path<ServerRef>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "GET /servers/{}/{}/with_channels",
        server_ref.host, server_ref.id
    );
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::get_with_channels(&server_ref),
    )
    .await?;
    let server_with_channels =
        ops::servers::get_with_channels(&state, &session, &server_ref).await?;
    Ok((StatusCode::OK, Json(server_with_channels)))
}

/// DELETE /servers/{host}/{id}
pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_ref): Path<ServerRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("DELETE /servers/{}/{}", server_ref.host, server_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::delete(&server_ref),
    )
    .await?;
    ops::servers::delete(&state, &session, &server_ref).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /servers/{host}/{id}/move
pub async fn move_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_ref): Path<ServerRef>,
    Json(server_move): Json<ServerMove>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "POST /servers/{}/{}/move\nserver_move = {:#?}",
        server_ref.host, server_ref.id, server_move
    );
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::move_server(),
    )
    .await?;
    let server_refs =
        ops::servers::move_server(&state, &session, server_ref, server_move)
            .await?;
    Ok((StatusCode::OK, Json(server_refs)))
}

/// PATCH /servers/{host}/{id}
pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_ref): Path<ServerRef>,
    Json(update): Json<runelink_types::server::ServerUpdate>,
) -> ApiResult<impl IntoResponse> {
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::manage(&server_ref),
    )
    .await?;
    let resource =
        ops::servers::update(&state, &session, &server_ref, &update).await?;
    Ok((StatusCode::OK, Json(resource)))
}
