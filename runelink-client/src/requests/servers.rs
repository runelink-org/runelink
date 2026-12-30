use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    host::Host,
    server::{
        JoinedServer, NewServer, Server, ServerMove, ServerPreview, ServerRef,
        ServerWithChannels,
    },
    user::UserRef,
};

use crate::{error::Result, requests};

use super::{delete_authed, fetch_json, fetch_json_authed, post_json_authed};

pub async fn create(
    client: &Client,
    api_url: &str,
    access_token: &str,
    new_server: &NewServer,
    target_host: Option<&Host>,
) -> Result<Server> {
    let mut url = format!("{api_url}/servers");
    if let Some(host) = target_host {
        url = format!("{url}?target_host={host}");
    }
    info!("creating server: {url}");
    post_json_authed::<_, Server>(
        client,
        &url,
        access_token,
        new_server,
        Capability::ServersCreate,
    )
    .await
}

/// The servers that a host shows to everyone. Those that a user is invited to
/// are only marked given their token, which also tells the host who they are.
pub async fn fetch_discoverable(
    client: &Client,
    api_url: &str,
    access_token: Option<&str>,
    target_host: Option<&Host>,
) -> Result<Vec<ServerPreview>> {
    let mut url = format!("{api_url}/servers");
    if let Some(host) = target_host {
        url = format!("{url}?target_host={host}");
    }
    info!("fetching discoverable servers: {url}");
    let capability = Capability::ServersRead;
    match access_token {
        Some(token) => fetch_json_authed(client, &url, token, capability).await,
        None => fetch_json(client, &url, capability).await,
    }
}

pub async fn fetch_preview(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    invite_code: Option<&str>,
) -> Result<ServerPreview> {
    let mut url = format!(
        "{api_url}/servers/{}/{}/preview",
        server_ref.host, server_ref.id
    );
    info!("fetching server preview: {url}");
    if let Some(invite_code) = invite_code {
        let query = serde_urlencoded::to_string([("invite_code", invite_code)])
            .expect("strings serialize to a query string");
        url = format!("{url}?{query}");
    }
    fetch_json_authed(client, &url, access_token, Capability::ServersRead).await
}

pub async fn fetch_by_id(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
) -> Result<Server> {
    let url =
        format!("{api_url}/servers/{}/{}", server_ref.host, server_ref.id);
    info!("fetching server: {url}");
    fetch_json_authed::<Server>(
        client,
        &url,
        access_token,
        Capability::ServersRead,
    )
    .await
}

pub async fn fetch_by_user(
    client: &Client,
    api_url: &str,
    access_token: &str,
    user_ref: UserRef,
) -> Result<Vec<Server>> {
    let servers = requests::memberships::fetch_by_user(
        client,
        api_url,
        access_token,
        user_ref,
    )
    .await?
    .into_iter()
    .map(|m| m.server)
    .collect();
    info!("converted memberships to servers");
    Ok(servers)
}

pub async fn fetch_with_channels(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
) -> Result<ServerWithChannels> {
    let url = format!(
        "{api_url}/servers/{}/{}/with_channels",
        server_ref.host, server_ref.id
    );
    info!("fetching server with channels (federation): {url}");
    fetch_json_authed::<ServerWithChannels>(
        client,
        &url,
        access_token,
        Capability::ServersRead,
    )
    .await
}

/// The servers on a host, the user's own by default, that the user is in,
/// with their channels and threads.
pub async fn fetch_joined(
    client: &Client,
    api_url: &str,
    access_token: &str,
    target_host: Option<&Host>,
) -> Result<Vec<JoinedServer>> {
    let mut url = format!("{api_url}/servers/joined");
    if let Some(host) = target_host {
        url = format!("{url}?target_host={host}");
    }
    info!("fetching joined servers: {url}");
    fetch_json_authed(client, &url, access_token, Capability::ServersReadJoined)
        .await
}

pub async fn delete(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
) -> Result<()> {
    let url =
        format!("{api_url}/servers/{}/{}", server_ref.host, server_ref.id);
    info!("deleting server: {url}");
    delete_authed(client, &url, access_token, Capability::ServersDelete).await
}

/// Move a server among those the user is in. Returns them in their new order.
pub async fn move_server(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    server_move: &ServerMove,
) -> Result<Vec<ServerRef>> {
    let url = format!(
        "{api_url}/servers/{}/{}/move",
        server_ref.host, server_ref.id
    );
    info!("moving server: {url}");
    post_json_authed::<ServerMove, Vec<ServerRef>>(
        client,
        &url,
        access_token,
        server_move,
        Capability::ServersMove,
    )
    .await
}

pub async fn update(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    update: &runelink_types::server::ServerUpdate,
) -> Result<Server> {
    let url =
        format!("{api_url}/servers/{}/{}", server_ref.host, server_ref.id);
    super::patch_json_authed(
        client,
        &url,
        access_token,
        update,
        Capability::ServersUpdate,
    )
    .await
}
