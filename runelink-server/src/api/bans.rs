use axum::{
    extract::{Json, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use log::debug;
use runelink_types::{
    ban::ServerBanTarget,
    host::Host,
    server::{ServerId, ServerRef},
};
use serde::Deserialize;

use crate::{
    auth::{Principal, authorize},
    error::ApiResult,
    ops,
    state::AppState,
};

#[derive(Deserialize, Debug)]
pub struct BanQueryParams {
    /// Everyone on the host if absent.
    pub user_name: Option<String>,
}

/// POST /servers/{host}/{id}/bans
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_ref): Path<ServerRef>,
    Json(target): Json<ServerBanTarget>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /servers/{}/{}/bans", server_ref.host, server_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::manage(&server_ref),
    )
    .await?;
    let ban = ops::bans::create(&state, &session, &server_ref, target).await?;
    Ok((StatusCode::CREATED, Json(ban)))
}

/// GET /servers/{host}/{id}/bans
pub async fn get_by_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_ref): Path<ServerRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /servers/{}/{}/bans", server_ref.host, server_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::manage(&server_ref),
    )
    .await?;
    let bans = ops::bans::get_by_server(&state, &session, &server_ref).await?;
    Ok((StatusCode::OK, Json(bans)))
}

/// DELETE /servers/{host}/{id}/bans/{banned_host}
pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((host, id, banned_host)): Path<(Host, ServerId, Host)>,
    Query(params): Query<BanQueryParams>,
) -> ApiResult<impl IntoResponse> {
    debug!("DELETE /servers/{host}/{id}/bans/{banned_host}");
    let server_ref = ServerRef::new(host, id);
    let target = ServerBanTarget {
        host: banned_host,
        user_name: params.user_name,
    };
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::manage(&server_ref),
    )
    .await?;
    ops::bans::delete(&state, &session, &server_ref, target).await?;
    Ok(StatusCode::NO_CONTENT)
}
