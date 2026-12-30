use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    profile::ProfileUpdate,
    server::{
        FullServerMembership, NewServerMembership, ServerMembership,
        ServerMembershipUpdate, ServerRef,
    },
    user::UserRef,
};

use crate::error::Result;

use super::{
    delete_authed, fetch_json_authed, patch_json_authed, post_json_authed,
    user_path,
};

pub async fn fetch_by_user(
    client: &Client,
    api_url: &str,
    access_token: &str,
    user_ref: UserRef,
) -> Result<Vec<ServerMembership>> {
    let url = format!("{api_url}/users/{}/servers", user_path(&user_ref));
    info!("fetching memberships by user: {url}");
    fetch_json_authed::<Vec<ServerMembership>>(
        client,
        &url,
        access_token,
        Capability::MembershipsRead,
    )
    .await
}

pub async fn fetch_members_by_server(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
) -> Result<Vec<runelink_types::ServerMember>> {
    let url = format!(
        "{api_url}/servers/{}/{}/users",
        server_ref.host, server_ref.id
    );
    info!("fetching members by server: {url}");
    fetch_json_authed::<Vec<runelink_types::ServerMember>>(
        client,
        &url,
        access_token,
        Capability::MembershipsRead,
    )
    .await
}

pub async fn fetch_member_by_user_and_server(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    user_ref: UserRef,
) -> Result<runelink_types::ServerMember> {
    let url = format!(
        "{api_url}/servers/{}/{}/users/{}",
        server_ref.host,
        server_ref.id,
        user_path(&user_ref)
    );
    info!("fetching member by user and server: {url}");
    fetch_json_authed::<runelink_types::ServerMember>(
        client,
        &url,
        access_token,
        Capability::MembershipsRead,
    )
    .await
}

pub async fn create(
    client: &Client,
    api_url: &str,
    access_token: &str,
    new_membership: &NewServerMembership,
) -> Result<FullServerMembership> {
    let server_ref = &new_membership.server_ref;
    let url = format!(
        "{api_url}/servers/{}/{}/users",
        server_ref.host, server_ref.id
    );
    info!("creating membership: {url}");
    post_json_authed::<NewServerMembership, FullServerMembership>(
        client,
        &url,
        access_token,
        new_membership,
        Capability::MembershipsWrite,
    )
    .await
}

pub async fn update(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    user_ref: &UserRef,
    membership_update: &ServerMembershipUpdate,
) -> Result<FullServerMembership> {
    let url = format!(
        "{api_url}/servers/{}/{}/users/{}",
        server_ref.host,
        server_ref.id,
        user_path(user_ref)
    );
    info!("updating server membership: {url}");
    patch_json_authed(
        client,
        &url,
        access_token,
        membership_update,
        Capability::MembershipsWrite,
    )
    .await
}

/// Change the user's own server profile.
pub async fn update_profile(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    user_ref: &UserRef,
    profile_update: &ProfileUpdate,
) -> Result<FullServerMembership> {
    let url = format!(
        "{api_url}/servers/{}/{}/users/{}/profile",
        server_ref.host,
        server_ref.id,
        user_path(user_ref)
    );
    info!("updating server profile: {url}");
    patch_json_authed(
        client,
        &url,
        access_token,
        profile_update,
        Capability::MembershipsWrite,
    )
    .await
}

pub async fn delete(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    user_ref: UserRef,
) -> Result<()> {
    let url = format!(
        "{api_url}/servers/{}/{}/users/{}",
        server_ref.host,
        server_ref.id,
        user_path(&user_ref)
    );
    info!("deleting server membership: {url}");
    delete_authed(client, &url, access_token, Capability::MembershipsWrite)
        .await
}
