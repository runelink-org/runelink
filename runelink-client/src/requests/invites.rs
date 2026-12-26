use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    invite::{NewServerInvite, ServerInvite, ServerInviteUpdate},
    server::ServerRef,
};

use crate::error::Result;

use super::{
    fetch_json_authed, patch_json_authed, path_segment, post_json_authed,
};

pub async fn create(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    new_invite: &NewServerInvite,
) -> Result<ServerInvite> {
    let url = invites_url(api_url, server_ref);
    info!("creating invite: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        new_invite,
        Capability::ServerInvitesWrite,
    )
    .await
}

pub async fn fetch_by_server(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    include_spent: bool,
) -> Result<Vec<ServerInvite>> {
    let url = format!(
        "{}?include_spent={include_spent}",
        invites_url(api_url, server_ref)
    );
    info!("fetching invites: {url}");
    fetch_json_authed(client, &url, access_token, Capability::ServerInvitesRead)
        .await
}

pub async fn update(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    invite_code: &str,
    update: &ServerInviteUpdate,
) -> Result<ServerInvite> {
    let url = invites_url(api_url, server_ref);
    // Codes let people join, so they stay out of logs
    info!("updating invite: {url}");
    let url = format!("{url}/{}", path_segment(invite_code));
    patch_json_authed(
        client,
        &url,
        access_token,
        update,
        Capability::ServerInvitesWrite,
    )
    .await
}

pub async fn revoke(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    invite_code: &str,
) -> Result<ServerInvite> {
    let url = invites_url(api_url, server_ref);
    info!("revoking invite: {url}");
    let url = format!("{url}/{}/revoke", path_segment(invite_code));
    post_json_authed(
        client,
        &url,
        access_token,
        &(),
        Capability::ServerInvitesWrite,
    )
    .await
}

fn invites_url(api_url: &str, server_ref: &ServerRef) -> String {
    format!(
        "{api_url}/servers/{}/{}/invites",
        server_ref.host, server_ref.id
    )
}
