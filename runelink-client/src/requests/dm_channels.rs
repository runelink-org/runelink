use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    dm_channel::{
        DmChannel, DmChannelMember, DmChannelMembership,
        DmChannelMembershipUpdate, DmChannelRef, DmChannelUpdate,
        FullDmChannelMembership, NewDmChannel, NewDmChannelMembership,
    },
    host::Host,
    user::UserRef,
};

use crate::error::Result;

use super::{
    delete_authed, fetch_json_authed, patch_json_authed, post_json_authed,
};

fn dm_channel_url(api_url: &str, dm_channel_ref: &DmChannelRef) -> String {
    format!(
        "{api_url}/dm_channels/{}/{}",
        dm_channel_ref.host, dm_channel_ref.id
    )
}

/// Create a DM channel with the authenticated user on `target_host`, which
/// defaults to their home host.
pub async fn create(
    client: &Client,
    api_url: &str,
    access_token: &str,
    new_dm_channel: &NewDmChannel,
    target_host: Option<&Host>,
) -> Result<DmChannel> {
    let mut url = format!("{api_url}/dm_channels");
    if let Some(host) = target_host {
        url = format!("{url}?target_host={host}");
    }
    info!("creating DM channel: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        new_dm_channel,
        Capability::DmChannelsCreate,
    )
    .await
}

pub async fn fetch_by_id(
    client: &Client,
    api_url: &str,
    access_token: &str,
    dm_channel_ref: &DmChannelRef,
) -> Result<DmChannel> {
    let url = dm_channel_url(api_url, dm_channel_ref);
    info!("fetching DM channel: {url}");
    fetch_json_authed(client, &url, access_token, Capability::DmChannelsRead)
        .await
}

pub async fn update(
    client: &Client,
    api_url: &str,
    access_token: &str,
    dm_channel_ref: &DmChannelRef,
    update: &DmChannelUpdate,
) -> Result<DmChannel> {
    let url = dm_channel_url(api_url, dm_channel_ref);
    info!("updating DM channel: {url}");
    patch_json_authed(
        client,
        &url,
        access_token,
        update,
        Capability::DmChannelsUpdate,
    )
    .await
}

/// The DM channels a user is in, which only they may list, from their home
/// host.
pub async fn fetch_by_user(
    client: &Client,
    api_url: &str,
    access_token: &str,
    user_ref: &UserRef,
) -> Result<Vec<DmChannelMembership>> {
    let url = format!(
        "{api_url}/users/{}/{}/dm_channels",
        user_ref.host, user_ref.name
    );
    info!("fetching DM channels by user: {url}");
    fetch_json_authed(client, &url, access_token, Capability::DmMembershipsRead)
        .await
}

pub async fn fetch_members(
    client: &Client,
    api_url: &str,
    access_token: &str,
    dm_channel_ref: &DmChannelRef,
) -> Result<Vec<DmChannelMember>> {
    let url = format!("{}/users", dm_channel_url(api_url, dm_channel_ref));
    info!("fetching DM channel members: {url}");
    fetch_json_authed(client, &url, access_token, Capability::DmMembershipsRead)
        .await
}

/// Add a member to a group DM channel.
pub async fn create_membership(
    client: &Client,
    api_url: &str,
    access_token: &str,
    new_membership: &NewDmChannelMembership,
) -> Result<FullDmChannelMembership> {
    let url = format!(
        "{}/users",
        dm_channel_url(api_url, &new_membership.dm_channel_ref)
    );
    info!("creating DM channel membership: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        new_membership,
        Capability::DmMembershipsWrite,
    )
    .await
}

/// Change the role of a group DM channel's member.
pub async fn update_membership(
    client: &Client,
    api_url: &str,
    access_token: &str,
    dm_channel_ref: &DmChannelRef,
    user_ref: &UserRef,
    membership_update: &DmChannelMembershipUpdate,
) -> Result<FullDmChannelMembership> {
    let url = format!(
        "{}/users/{}/{}",
        dm_channel_url(api_url, dm_channel_ref),
        user_ref.host,
        user_ref.name
    );
    info!("updating DM channel membership: {url}");
    patch_json_authed(
        client,
        &url,
        access_token,
        membership_update,
        Capability::DmMembershipsWrite,
    )
    .await
}

/// Remove a member from a group DM channel, or leave it.
pub async fn delete_membership(
    client: &Client,
    api_url: &str,
    access_token: &str,
    dm_channel_ref: &DmChannelRef,
    user_ref: &UserRef,
) -> Result<()> {
    let url = format!(
        "{}/users/{}/{}",
        dm_channel_url(api_url, dm_channel_ref),
        user_ref.host,
        user_ref.name
    );
    info!("deleting DM channel membership: {url}");
    delete_authed(client, &url, access_token, Capability::DmMembershipsWrite)
        .await
}
