use log::info;
use reqwest::{Body, Client, Response, header::CONTENT_LENGTH};
use runelink_types::{
    Host,
    asset::{
        Asset, AssetId, AssetRef, AssetStoreLimits, AssetStoreLimitsUpdate,
        AssetUpload, AssetUrl, NewAsset, UserAssetLimits,
        UserAssetLimitsUpdate,
    },
    capability::Capability,
    channel::TextChannelRef,
    user::UserRef,
};

use crate::error::{Error, Result};

use super::{
    delete_authed, fetch_json_authed, patch_json_authed, post_json_authed,
    user_path,
};

/// The most to read of why a file couldn't be sent or downloaded.
const MAX_ERROR_BYTES: usize = 64 * 1024;

/// Start uploading a file to the asset store that a text channel's messages
/// use, so that messages there can have it as an attachment. Then [`send_file`]
/// sends it to the returned URL, and [`complete`] finishes the upload. If one of
/// them fails, [`delete`] frees the room that the asset store holds for the
/// file.
pub async fn create(
    client: &Client,
    api_url: &str,
    access_token: &str,
    text_channel_ref: &TextChannelRef,
    new_asset: &NewAsset,
) -> Result<AssetUpload> {
    let url = format!(
        "{api_url}/text_channels/{}/{}/assets",
        text_channel_ref.host, text_channel_ref.id
    );
    info!("creating asset: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        new_asset,
        Capability::AssetsWrite,
    )
    .await
}

/// Finish an upload, once its file was sent.
pub async fn complete(
    client: &Client,
    api_url: &str,
    access_token: &str,
    asset_ref: &AssetRef,
) -> Result<Asset> {
    let url = format!(
        "{api_url}/assets/{}/{}/complete",
        asset_ref.host, asset_ref.id
    );
    info!("completing asset: {url}");
    post_json_authed(client, &url, access_token, &(), Capability::AssetsWrite)
        .await
}

/// Send a file of `size` bytes to an [`AssetUpload`]'s URL.
pub async fn send_file(
    client: &Client,
    url: &str,
    size: u64,
    body: impl Into<Body>,
) -> Result<()> {
    let response = client
        .put(url)
        // Streams have no known size otherwise, which storage may need
        .header(CONTENT_LENGTH, size)
        .body(body)
        .send()
        .await
        .map_err(without_url)?;
    check_status(response).await?;
    Ok(())
}

/// Delete an asset of the user's that was never attached to a message.
pub async fn delete(
    client: &Client,
    api_url: &str,
    access_token: &str,
    asset_ref: &AssetRef,
) -> Result<()> {
    let url = format!("{api_url}/assets/{}/{}", asset_ref.host, asset_ref.id);
    info!("deleting asset: {url}");
    delete_authed(client, &url, access_token, Capability::AssetsWrite).await
}

/// Get URLs to download assets of one host, which only work for a few minutes.
/// Assets that no longer exist are left out. With `download`, browsers save the
/// files, rather than show those they can.
pub async fn fetch_urls(
    client: &Client,
    api_url: &str,
    access_token: &str,
    host: &Host,
    asset_ids: &[AssetId],
    download: bool,
) -> Result<Vec<AssetUrl>> {
    let url = format!("{api_url}/assets/{host}/urls?download={download}");
    info!("fetching asset URLs: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        &asset_ids,
        Capability::AssetsRead,
    )
    .await
}

/// Get how much a user of any host can upload to the host at `api_url`. Only
/// its host admins can get and change limits.
pub async fn fetch_user_limits(
    client: &Client,
    api_url: &str,
    access_token: &str,
    user_ref: &UserRef,
) -> Result<UserAssetLimits> {
    let url = format!("{api_url}/users/{}/asset_limits", user_path(user_ref));
    info!("fetching asset limits: {url}");
    fetch_json_authed(client, &url, access_token, Capability::AssetsRead).await
}

pub async fn update_user_limits(
    client: &Client,
    api_url: &str,
    access_token: &str,
    user_ref: &UserRef,
    update: &UserAssetLimitsUpdate,
) -> Result<UserAssetLimits> {
    let url = format!("{api_url}/users/{}/asset_limits", user_path(user_ref));
    info!("updating asset limits: {url}");
    patch_json_authed(
        client,
        &url,
        access_token,
        update,
        Capability::AssetsWrite,
    )
    .await
}

/// Get how much the asset store that a text channel's messages use can hold,
/// which must be on the host at `api_url`.
pub async fn fetch_store_limits(
    client: &Client,
    api_url: &str,
    access_token: &str,
    text_channel_ref: &TextChannelRef,
) -> Result<AssetStoreLimits> {
    let url = store_limits_url(api_url, text_channel_ref);
    info!("fetching asset limits: {url}");
    fetch_json_authed(client, &url, access_token, Capability::AssetsRead).await
}

pub async fn update_store_limits(
    client: &Client,
    api_url: &str,
    access_token: &str,
    text_channel_ref: &TextChannelRef,
    update: &AssetStoreLimitsUpdate,
) -> Result<AssetStoreLimits> {
    let url = store_limits_url(api_url, text_channel_ref);
    info!("updating asset limits: {url}");
    patch_json_authed(
        client,
        &url,
        access_token,
        update,
        Capability::AssetsWrite,
    )
    .await
}

fn store_limits_url(api_url: &str, channel: &TextChannelRef) -> String {
    let TextChannelRef { host, id } = channel;
    format!("{api_url}/text_channels/{host}/{id}/asset_limits")
}

/// Download from an [`AssetUrl`]'s URL. The response's body is the file.
pub async fn download(client: &Client, url: &str) -> Result<Response> {
    let response = client.get(url).send().await.map_err(without_url)?;
    check_status(response).await
}

/// Whoever has the URL can use it, so it must not be shown or logged.
fn without_url(error: reqwest::Error) -> Error {
    error.without_url().into()
}

async fn check_status(mut response: Response) -> Result<Response> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    // Whoever has the file chooses how much to reply with
    let mut message = Vec::new();
    while message.len() < MAX_ERROR_BYTES
        && let Ok(Some(chunk)) = response.chunk().await
    {
        message.extend_from_slice(&chunk);
    }
    let message = String::from_utf8_lossy(&message).into_owned();
    Err(Error::from_status(status, message))
}
