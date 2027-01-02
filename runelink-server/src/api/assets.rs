use axum::{
    body::Body,
    extract::{Json, Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use log::debug;
use runelink_types::{
    asset::{
        AssetId, AssetRef, AssetStoreLimitsUpdate, NewAsset,
        UserAssetLimitsUpdate,
    },
    channel::TextChannelRef,
    host::Host,
    user::UserRef,
};
use serde::Deserialize;

use super::authorize_client;
use crate::{
    asset_urls::Operation,
    auth::{Principal, authorize},
    error::{ApiError, ApiResult},
    ops, queries,
    state::AppState,
};

/// POST /text_channels/{host}/{id}/assets
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(text_channel_ref): Path<TextChannelRef>,
    Json(new_asset): Json<NewAsset>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /text_channels/{text_channel_ref}/assets\n{new_asset:#?}");
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::assets::auth::create(&state, &text_channel_ref).await?,
    )
    .await?;
    let upload =
        ops::assets::create(&state, &session, &text_channel_ref, &new_asset)
            .await?;
    Ok((StatusCode::CREATED, Json(upload)))
}

/// POST /assets/{host}/{id}/complete
pub async fn complete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(asset_ref): Path<AssetRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /assets/{asset_ref}/complete");
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::assets::auth::manage(&state, &asset_ref).await?,
    )
    .await?;
    let asset = ops::assets::complete(&state, &session, &asset_ref).await?;
    Ok(Json(asset))
}

/// DELETE /assets/{host}/{id}
pub async fn delete(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(asset_ref): Path<AssetRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("DELETE /assets/{asset_ref}");
    let session = authorize(
        &state,
        Principal::from_client_headers(&headers, &state).await?,
        ops::assets::auth::manage(&state, &asset_ref).await?,
    )
    .await?;
    ops::assets::delete(&state, &session, &asset_ref).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize, Debug)]
pub struct AssetUrlQueryParams {
    /// Whether browsers save the files, rather than show those they can.
    #[serde(default)]
    pub download: bool,
}

/// POST /assets/{host}/urls
pub async fn get_urls(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(host): Path<Host>,
    Query(params): Query<AssetUrlQueryParams>,
    Json(asset_ids): Json<Vec<AssetId>>,
) -> ApiResult<impl IntoResponse> {
    debug!("POST /assets/{host}/urls\n{params:?}\nasset_ids = {asset_ids:?}");
    let requirement = ops::assets::auth::get_urls();
    let session = authorize_client(&state, &headers, requirement).await?;
    let download = params.download;
    let urls =
        ops::assets::get_urls(&state, &session, &host, &asset_ids, download)
            .await?;
    Ok(Json(urls))
}

/// GET /users/{host}/{name}/asset_limits
pub async fn get_user_limits(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((host, name)): Path<(Host, String)>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /users/{host}/{name}/asset_limits");
    let requirement = ops::assets::auth::limits();
    authorize_client(&state, &headers, requirement).await?;
    let user_ref = UserRef::new(name, host);
    let limits = ops::assets::get_user_limits(&state, &user_ref).await?;
    Ok(Json(limits))
}

/// PATCH /users/{host}/{name}/asset_limits
pub async fn update_user_limits(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((host, name)): Path<(Host, String)>,
    Json(update): Json<UserAssetLimitsUpdate>,
) -> ApiResult<impl IntoResponse> {
    debug!("PATCH /users/{host}/{name}/asset_limits\nupdate = {update:#?}");
    let requirement = ops::assets::auth::limits();
    authorize_client(&state, &headers, requirement).await?;
    let user_ref = UserRef::new(name, host);
    let limits =
        ops::assets::update_user_limits(&state, &user_ref, &update).await?;
    Ok(Json(limits))
}

/// GET /text_channels/{host}/{id}/asset_limits
pub async fn get_store_limits(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(text_channel_ref): Path<TextChannelRef>,
) -> ApiResult<impl IntoResponse> {
    debug!("GET /text_channels/{text_channel_ref}/asset_limits");
    let requirement = ops::assets::auth::limits();
    authorize_client(&state, &headers, requirement).await?;
    let limits =
        ops::assets::get_store_limits(&state, &text_channel_ref).await?;
    Ok(Json(limits))
}

/// PATCH /text_channels/{host}/{id}/asset_limits
pub async fn update_store_limits(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(text_channel_ref): Path<TextChannelRef>,
    Json(update): Json<AssetStoreLimitsUpdate>,
) -> ApiResult<impl IntoResponse> {
    debug!(
        "PATCH /text_channels/{text_channel_ref}/asset_limits\n\
         update = {update:#?}"
    );
    let requirement = ops::assets::auth::limits();
    authorize_client(&state, &headers, requirement).await?;
    let limits =
        ops::assets::update_store_limits(&state, &text_channel_ref, &update)
            .await?;
    Ok(Json(limits))
}

/// PUT /asset_files/{token}
pub async fn upload(
    State(state): State<AppState>,
    Path(token): Path<String>,
    body: Body,
) -> ApiResult<impl IntoResponse> {
    let (asset_id, user) =
        state.asset_urls.verify(Operation::Upload, &token)?;
    debug!("PUT /asset_files of {asset_id} with the URL of {user:?}");
    let uploads = &state.asset_uploads;
    let claim = uploads.claim(asset_id)?;
    // Nobody else can complete it while it is claimed
    let stored = queries::assets::get_by_id(&*state.db_pool, asset_id).await?;
    if stored.is_complete {
        return Err(ApiError::Conflict("The upload was completed".into()));
    }
    let asset = stored.asset;
    let part = uploads.receive(claim, &asset, body).await?;
    // Goes on if the client disconnects, since a storage may still store a file
    // after being cancelled, which could replace a later upload
    tokio::spawn(
        async move { state.asset_storage.store(&asset, &part.path).await },
    )
    .await
    .map_err(|e| ApiError::Internal(format!("storing a file: {e}")))??;
    Ok(StatusCode::NO_CONTENT)
}

/// GET /asset_files/{token}
pub async fn download(
    State(state): State<AppState>,
    Path(token): Path<String>,
    request: Request,
) -> ApiResult<Response> {
    let (asset_id, user) =
        state.asset_urls.verify(Operation::Download, &token)?;
    debug!("GET /asset_files of {asset_id} with the URL of {user:?}");
    let stored = queries::assets::get_by_id(&*state.db_pool, asset_id).await?;
    state.asset_storage.serve(&stored.asset, request).await
}
