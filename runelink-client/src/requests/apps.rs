use log::info;
use reqwest::Client;
use runelink_types::{
    app::{
        AppAuthorization, AppAuthorizationPreview, AppAuthorizationRequest,
        NewAppAuthorization,
    },
    capability::Capability,
};

use crate::error::Result;

use super::post_json_authed;

/// Check an app's request to be connected, before the user decides.
pub async fn preview_authorization(
    client: &Client,
    api_url: &str,
    access_token: &str,
    request: &AppAuthorizationRequest,
) -> Result<AppAuthorizationPreview> {
    let url = format!("{api_url}/apps/authorizations/preview");
    info!("previewing app authorization: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        request,
        Capability::LoginsRead,
    )
    .await
}

/// Let an app log in as the user, or as one of their linked accounts.
pub async fn authorize(
    client: &Client,
    api_url: &str,
    access_token: &str,
    new_authorization: &NewAppAuthorization,
) -> Result<AppAuthorization> {
    let url = format!("{api_url}/apps/authorizations");
    info!("authorizing app: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        new_authorization,
        Capability::LoginsWrite,
    )
    .await
}
