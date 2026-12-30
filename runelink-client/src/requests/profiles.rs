use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    channel::{TextChannelOwner, TextChannelOwnerRef},
    profile::{FullProfile, NewProfile, ProfileRef, ProfileUpdate},
};

use crate::error::Result;

use super::{fetch_json_authed, patch_json_authed, post_json_authed};

/// Create a message profile of a server or group DM channel.
pub async fn create(
    client: &Client,
    api_url: &str,
    access_token: &str,
    owner_ref: &TextChannelOwnerRef,
    new_profile: &NewProfile,
) -> Result<FullProfile> {
    let host = &owner_ref.host;
    let url = match owner_ref.id {
        TextChannelOwner::Server(id) => {
            format!("{api_url}/servers/{host}/{id}/profiles")
        }
        TextChannelOwner::DmChannel(id) => {
            format!("{api_url}/dm_channels/{host}/{id}/profiles")
        }
    };
    info!("creating profile: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        new_profile,
        Capability::ProfilesWrite,
    )
    .await
}

pub async fn fetch_by_ref(
    client: &Client,
    api_url: &str,
    access_token: &str,
    profile_ref: &ProfileRef,
) -> Result<FullProfile> {
    let url =
        format!("{api_url}/profiles/{}/{}", profile_ref.host, profile_ref.id);
    info!("fetching profile: {url}");
    fetch_json_authed(client, &url, access_token, Capability::ProfilesRead)
        .await
}

/// Change a message profile.
pub async fn update(
    client: &Client,
    api_url: &str,
    access_token: &str,
    profile_ref: &ProfileRef,
    profile_update: &ProfileUpdate,
) -> Result<FullProfile> {
    let url =
        format!("{api_url}/profiles/{}/{}", profile_ref.host, profile_ref.id);
    info!("updating profile: {url}");
    patch_json_authed(
        client,
        &url,
        access_token,
        profile_update,
        Capability::ProfilesWrite,
    )
    .await
}
