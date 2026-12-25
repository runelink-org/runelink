use axum::{
    extract::{Json, State},
    http::HeaderMap,
};
use log::debug;
use runelink_types::app::{
    AppAuthorization, AppAuthorizationPreview, AppAuthorizationRequest,
    NewAppAuthorization,
};

use crate::{api::authorize_client, error::ApiResult, ops, state::AppState};

/// POST /apps/authorizations/preview
pub async fn preview_authorization(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<AppAuthorizationRequest>,
) -> ApiResult<Json<AppAuthorizationPreview>> {
    debug!("POST /apps/authorizations/preview\nrequest = {request:#?}");
    authorize_client(&state, &headers, ops::logins::auth::manage()).await?;
    let preview = ops::apps::preview_authorization(&state, request).await?;
    Ok(Json(preview))
}

/// POST /apps/authorizations
pub async fn authorize(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(new_authorization): Json<NewAppAuthorization>,
) -> ApiResult<Json<AppAuthorization>> {
    debug!(
        "POST /apps/authorizations\nnew_authorization = {new_authorization:#?}"
    );
    let session =
        authorize_client(&state, &headers, ops::logins::auth::manage()).await?;
    let authorization =
        ops::apps::authorize(&state, &session, new_authorization).await?;
    Ok(Json(authorization))
}
