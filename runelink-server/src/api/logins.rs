use axum::{
    extract::{Json, Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use log::debug;
use runelink_types::login::{LoginId, LoginSessionId, NewApiToken};

use crate::{api::authorize_client, error::ApiResult, ops, state::AppState};

/// GET /logins
pub async fn get_all(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /logins");
    let session =
        authorize_client(&state, &headers, ops::logins::auth::manage()).await?;
    let logins = ops::logins::get_all(&state, &session).await?;
    Ok((StatusCode::OK, Json(logins)))
}

/// POST /logins/api_tokens
pub async fn create_api_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(new_token): Json<NewApiToken>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /logins/api_tokens\nnew_token = {new_token:#?}");
    let session =
        authorize_client(&state, &headers, ops::logins::auth::manage()).await?;
    let created =
        ops::logins::create_api_token(&state, &session, new_token).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// DELETE /logins/{id}
pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(login_id): Path<LoginId>,
) -> ApiResult<impl IntoResponse> {
    debug!("DELETE /logins/{login_id}");
    let session =
        authorize_client(&state, &headers, ops::logins::auth::manage()).await?;
    ops::logins::delete(&state, &session, login_id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// GET /sessions
pub async fn get_sessions(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /sessions");
    let session =
        authorize_client(&state, &headers, ops::logins::auth::manage()).await?;
    let sessions = ops::logins::get_sessions(&state, &session).await?;
    Ok((StatusCode::OK, Json(sessions)))
}

/// DELETE /sessions/{id}
pub async fn delete_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(session_id): Path<LoginSessionId>,
) -> ApiResult<impl IntoResponse> {
    debug!("DELETE /sessions/{session_id}");
    let session =
        authorize_client(&state, &headers, ops::logins::auth::manage()).await?;
    ops::logins::delete_session(&state, &session, session_id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}
