use crate::{
    auth::{Principal, authorize},
    error::ApiResult,
    ops,
    state::AppState,
};
use axum::{
    extract::{Json, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use log::debug;
use runelink_types::{Host, NewUser, UserRef, user::UserUpdate};
use serde::Deserialize;

#[derive(Deserialize, Debug)]
pub struct UserQueryParams {
    pub target_host: Option<Host>,
}

/// POST /users
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(new_user): Json<NewUser>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /users\nnew_user = {:#?}", new_user);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state)?,
        ops::users::auth::create(),
    )
    .await?;
    let user = ops::users::create(&state, &session, &new_user).await?;
    Ok((StatusCode::CREATED, Json(user)))
}

/// GET /users
pub async fn get_all(
    State(state): State<AppState>,
    Query(params): Query<UserQueryParams>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /users?target_host={:?}", params.target_host);
    let users =
        ops::users::get_all(&state, params.target_host.as_ref()).await?;
    Ok((StatusCode::OK, Json(users)))
}

/// GET /users/{host}/{name}
pub async fn get_by_ref(
    State(state): State<AppState>,
    Path((host, name)): Path<(Host, String)>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /users/{host}/{name}");
    let user_ref = UserRef::new(name, host);
    let user = ops::users::get_by_ref(&state, user_ref).await?;
    Ok((StatusCode::OK, Json(user)))
}

/// GET /users/{host}/{name}/hosts
pub async fn get_associated_hosts(
    State(state): State<AppState>,
    Path((host, name)): Path<(Host, String)>,
    Query(params): Query<UserQueryParams>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "GET /users/{host}/{name}/hosts?target_host={:?}",
        params.target_host
    );
    let user_ref = UserRef::new(name, host);
    let hosts = ops::users::get_associated_hosts(
        &state,
        user_ref,
        params.target_host.as_ref(),
    )
    .await?;
    Ok((StatusCode::OK, Json(hosts)))
}

/// PATCH /users/{host}/{name}
pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((host, name)): Path<(Host, String)>,
    Json(user_update): Json<UserUpdate>,
) -> ApiResult<impl IntoResponse> {
    debug!("PATCH /users/{host}/{name}\nuser_update = {user_update:#?}");
    let user_ref = UserRef::new(name, host);
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state)?,
        ops::users::auth::update(user_ref.clone()),
    )
    .await?;
    let user =
        ops::users::update(&state, &session, user_ref, user_update).await?;
    Ok((StatusCode::OK, Json(user)))
}

/// DELETE /users/{host}/{name}
pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((host, name)): Path<(Host, String)>,
) -> ApiResult<impl IntoResponse> {
    let user_ref = UserRef::new(name.clone(), host.clone());
    debug!("DELETE /users/{host}/{name}");
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state)?,
        ops::users::auth::delete(user_ref.clone()),
    )
    .await?;
    ops::users::delete_home_user(&state, &session, &user_ref).await?;
    Ok(StatusCode::NO_CONTENT)
}
