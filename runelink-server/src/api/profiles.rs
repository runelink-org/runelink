use axum::{
    extract::{Json, Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use log::debug;
use runelink_types::{
    channel::TextChannelOwnerRef,
    dm_channel::DmChannelRef,
    profile::{NewProfile, ProfileRef, ProfileUpdate},
    server::ServerRef,
};

use super::authorize_client;
use crate::{
    auth::{Principal, authorize},
    error::ApiResult,
    ops,
    state::AppState,
};

/// POST /servers/{host}/{id}/profiles
pub async fn create_in_server(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(server_ref): Path<ServerRef>,
    Json(new_profile): Json<NewProfile>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "POST /servers/{}/{}/profiles",
        server_ref.host, server_ref.id
    );
    create(&state, &headers, server_ref.into(), new_profile).await
}

/// POST /dm_channels/{host}/{id}/profiles
pub async fn create_in_dm_channel(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(dm_channel_ref): Path<DmChannelRef>,
    Json(new_profile): Json<NewProfile>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "POST /dm_channels/{}/{}/profiles",
        dm_channel_ref.host, dm_channel_ref.id
    );
    create(&state, &headers, dm_channel_ref.into(), new_profile).await
}

async fn create(
    state: &AppState,
    headers: &HeaderMap,
    owner_ref: TextChannelOwnerRef,
    new_profile: NewProfile,
) -> ApiResult<impl IntoResponse + use<>> {
    let requirement = ops::profiles::auth::create(state, &owner_ref);
    let session = authorize_client(state, headers, requirement).await?;
    let profile =
        ops::profiles::create(state, &session, &owner_ref, &new_profile)
            .await?;
    Ok((StatusCode::CREATED, Json(profile)))
}

/// GET /profiles/{host}/{id}
pub async fn get_by_ref(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(profile_ref): Path<ProfileRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /profiles/{}/{}", profile_ref.host, profile_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::profiles::auth::get_by_ref(&state, &profile_ref).await?,
    )
    .await?;
    let profile =
        ops::profiles::get_by_ref(&state, &session, &profile_ref).await?;
    Ok((StatusCode::OK, Json(profile)))
}

/// PATCH /profiles/{host}/{id}
pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(profile_ref): Path<ProfileRef>,
    Json(profile_update): Json<ProfileUpdate>,
) -> ApiResult<impl IntoResponse> {
    debug!("PATCH /profiles/{}/{}", profile_ref.host, profile_ref.id);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::profiles::auth::update(&state, &profile_ref).await?,
    )
    .await?;
    let profile =
        ops::profiles::update(&state, &session, &profile_ref, profile_update)
            .await?;
    Ok((StatusCode::OK, Json(profile)))
}
