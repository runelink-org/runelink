use axum::{
    extract::{Json, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use log::debug;
use runelink_types::{
    dm_channel::{
        DmChannelId, DmChannelMembershipUpdate, DmChannelRef, DmChannelUpdate,
        NewDmChannel, NewDmChannelMembership,
    },
    host::Host,
    user::UserRef,
};
use serde::Deserialize;

use crate::{
    auth::{Principal, Requirement, authorize},
    error::{ApiError, ApiResult},
    ops,
    state::AppState,
};

#[derive(Deserialize, Debug)]
pub struct DmChannelQueryParams {
    pub target_host: Option<Host>,
}

async fn authorize_client(
    state: &AppState,
    headers: &HeaderMap,
    requirement: Requirement,
) -> ApiResult<crate::auth::Session> {
    authorize(
        state,
        Principal::from_client_headers(headers, state)?,
        requirement,
    )
    .await
}

/// POST /dm_channels
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Query(params): Query<DmChannelQueryParams>,
    Json(new_dm_channel): Json<NewDmChannel>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /dm_channels?target_host={:?}", params.target_host);
    let session =
        authorize_client(&state, &headers, ops::dm_channels::auth::create())
            .await?;
    let dm_channel = ops::dm_channels::create(
        &state,
        &session,
        &new_dm_channel,
        params.target_host.as_ref(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(dm_channel)))
}

/// GET /dm_channels/{host}/{id}
pub async fn get_by_id(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(dm_channel_ref): Path<DmChannelRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /dm_channels/{dm_channel_ref}");
    let session = authorize_client(
        &state,
        &headers,
        ops::dm_channels::auth::get_by_id(dm_channel_ref.clone()),
    )
    .await?;
    let dm_channel =
        ops::dm_channels::get_by_id(&state, &session, &dm_channel_ref).await?;
    Ok((StatusCode::OK, Json(dm_channel)))
}

/// PATCH /dm_channels/{host}/{id}
pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(dm_channel_ref): Path<DmChannelRef>,
    Json(update): Json<DmChannelUpdate>,
) -> ApiResult<impl IntoResponse> {
    debug!("PATCH /dm_channels/{dm_channel_ref}");
    let session = authorize_client(
        &state,
        &headers,
        ops::dm_channels::auth::update(dm_channel_ref.clone()),
    )
    .await?;
    let dm_channel =
        ops::dm_channels::update(&state, &session, &dm_channel_ref, &update)
            .await?;
    Ok((StatusCode::OK, Json(dm_channel)))
}

/// GET /users/{host}/{name}/dm_channels
pub async fn get_by_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((host, name)): Path<(Host, String)>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /users/{host}/{name}/dm_channels");
    let user_ref = UserRef::new(name, host);
    authorize_client(
        &state,
        &headers,
        ops::dm_channels::auth::get_by_user(user_ref.clone()),
    )
    .await?;
    let memberships = ops::dm_channels::get_by_user(&state, &user_ref).await?;
    Ok((StatusCode::OK, Json(memberships)))
}

/// GET /dm_channels/{host}/{id}/users
pub async fn get_members(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(dm_channel_ref): Path<DmChannelRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /dm_channels/{dm_channel_ref}/users");
    let session = authorize_client(
        &state,
        &headers,
        ops::dm_channels::auth::get_members(dm_channel_ref.clone()),
    )
    .await?;
    let members =
        ops::dm_channels::get_members(&state, &session, &dm_channel_ref)
            .await?;
    Ok((StatusCode::OK, Json(members)))
}

/// POST /dm_channels/{host}/{id}/users
pub async fn create_membership(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(dm_channel_ref): Path<DmChannelRef>,
    Json(new_membership): Json<NewDmChannelMembership>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /dm_channels/{dm_channel_ref}/users");
    if dm_channel_ref != new_membership.dm_channel_ref {
        return Err(ApiError::BadRequest(
            "DM channel in path does not match DM channel in membership".into(),
        ));
    }
    let session = authorize_client(
        &state,
        &headers,
        ops::dm_channels::auth::create_membership(&new_membership),
    )
    .await?;
    let membership =
        ops::dm_channels::create_membership(&state, &session, &new_membership)
            .await?;
    Ok((StatusCode::CREATED, Json(membership)))
}

/// PATCH /dm_channels/{host}/{id}/users/{user_host}/{name}
pub async fn update_membership(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((host, id, user_host, name)): Path<(Host, DmChannelId, Host, String)>,
    Json(membership_update): Json<DmChannelMembershipUpdate>,
) -> ApiResult<impl IntoResponse> {
    debug!("PATCH /dm_channels/{host}/{id}/users/{user_host}/{name}");
    let dm_channel_ref = DmChannelRef::new(host, id);
    let session = authorize_client(
        &state,
        &headers,
        ops::dm_channels::auth::update_membership(dm_channel_ref.clone()),
    )
    .await?;
    let membership = ops::dm_channels::update_membership(
        &state,
        &session,
        &dm_channel_ref,
        UserRef::new(name, user_host),
        membership_update,
    )
    .await?;
    Ok((StatusCode::OK, Json(membership)))
}

/// DELETE /dm_channels/{host}/{id}/users/{user_host}/{name}
pub async fn delete_membership(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((host, id, user_host, name)): Path<(Host, DmChannelId, Host, String)>,
) -> ApiResult<impl IntoResponse> {
    debug!("DELETE /dm_channels/{host}/{id}/users/{user_host}/{name}");
    let dm_channel_ref = DmChannelRef::new(host, id);
    let user_ref = UserRef::new(name, user_host);
    let session = authorize_client(
        &state,
        &headers,
        ops::dm_channels::auth::delete(
            dm_channel_ref.clone(),
            user_ref.clone(),
        ),
    )
    .await?;
    ops::dm_channels::delete_membership(
        &state,
        &session,
        &dm_channel_ref,
        &user_ref,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}
