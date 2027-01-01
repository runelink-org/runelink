use axum::{
    extract::{Json, Path, State},
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
};
use log::debug;
use runelink_types::login::{
    ApiTokenUpdate, LinkedAccountLogin, LoginId, LoginSessionId, NewApiToken,
    NewLinkedAccount, NewPassword,
};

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

/// PATCH /logins/api_tokens/{id}
pub async fn update_api_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(login_id): Path<LoginId>,
    Json(update): Json<ApiTokenUpdate>,
) -> ApiResult<impl IntoResponse> {
    debug!("PATCH /logins/api_tokens/{login_id}\nupdate = {update:#?}");
    let session =
        authorize_client(&state, &headers, ops::logins::auth::manage()).await?;
    let login =
        ops::logins::update_api_token(&state, &session, login_id, update)
            .await?;
    Ok((StatusCode::OK, Json(login)))
}

/// POST /logins/password
pub async fn create_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(new_password): Json<NewPassword>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /logins/password");
    let session =
        authorize_client(&state, &headers, ops::logins::auth::manage()).await?;
    let login =
        ops::logins::create_password(&state, &session, new_password).await?;
    Ok((StatusCode::CREATED, Json(login)))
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

/// GET /linked_accounts
pub async fn get_linked_accounts(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /linked_accounts");
    let session =
        authorize_client(&state, &headers, ops::logins::auth::manage()).await?;
    let users = ops::logins::get_linked_accounts(&state, &session).await?;
    Ok((StatusCode::OK, Json(users)))
}

/// POST /linked_accounts
pub async fn create_linked_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(new_account): Json<NewLinkedAccount>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /linked_accounts\nnew_account = {new_account:#?}");
    let session =
        authorize_client(&state, &headers, ops::logins::auth::manage()).await?;
    let user =
        ops::logins::create_linked_account(&state, &session, new_account)
            .await?;
    Ok((StatusCode::CREATED, Json(user)))
}

/// POST /linked_accounts/sessions
pub async fn log_in_linked_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(login): Json<LinkedAccountLogin>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /linked_accounts/sessions\nlogin = {login:#?}");
    let session =
        authorize_client(&state, &headers, ops::logins::auth::manage()).await?;
    let tokens =
        ops::logins::log_in_linked_account(&state, &session, login).await?;
    Ok((StatusCode::CREATED, Json(tokens)))
}
