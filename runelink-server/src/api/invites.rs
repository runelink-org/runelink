use axum::{
    extract::{Json, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use log::debug;
use runelink_types::{
    host::Host,
    invite::{NewServerInvite, ServerInviteUpdate},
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
pub struct InviteQueryParams {
    #[serde(default)]
    pub include_spent: bool,
}

/// POST /servers/{host}/{id}/invites
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_ref): Path<ServerRef>,
    Json(new_invite): Json<NewServerInvite>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "POST /servers/{}/{}/invites",
        server_ref.host, server_ref.id
    );
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::manage(&server_ref),
    )
    .await?;
    let invite =
        ops::invites::create(&state, &session, &server_ref, new_invite).await?;
    Ok((StatusCode::CREATED, Json(invite)))
}

/// GET /servers/{host}/{id}/invites
pub async fn get_by_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_ref): Path<ServerRef>,
    Query(params): Query<InviteQueryParams>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /servers/{}/{}/invites", server_ref.host, server_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::manage(&server_ref),
    )
    .await?;
    let invites = ops::invites::get_by_server(
        &state,
        &session,
        &server_ref,
        params.include_spent,
    )
    .await?;
    Ok((StatusCode::OK, Json(invites)))
}

/// PATCH /servers/{host}/{id}/invites/{invite_code}
pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((host, id, invite_code)): Path<(Host, ServerId, String)>,
    Json(invite_update): Json<ServerInviteUpdate>,
) -> ApiResult<impl IntoResponse> {
    debug!("PATCH /servers/{host}/{id}/invites");
    let server_ref = ServerRef::new(host, id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::manage(&server_ref),
    )
    .await?;
    let invite = ops::invites::update(
        &state,
        &session,
        &server_ref,
        invite_code,
        invite_update,
    )
    .await?;
    Ok((StatusCode::OK, Json(invite)))
}

/// POST /servers/{host}/{id}/invites/{invite_code}/revoke
pub async fn revoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((host, id, invite_code)): Path<(Host, ServerId, String)>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /servers/{host}/{id}/invites/revoke");
    let server_ref = ServerRef::new(host, id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::servers::auth::manage(&server_ref),
    )
    .await?;
    let invite =
        ops::invites::revoke(&state, &session, &server_ref, invite_code)
            .await?;
    Ok((StatusCode::OK, Json(invite)))
}
