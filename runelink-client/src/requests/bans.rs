use log::info;
use reqwest::Client;
use runelink_types::{
    ban::{ServerBan, ServerBanTarget},
    capability::Capability,
    server::ServerRef,
};

use crate::error::Result;

use super::{delete_authed, fetch_json_authed, post_json_authed};

pub async fn create(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    target: &ServerBanTarget,
) -> Result<ServerBan> {
    let url = bans_url(api_url, server_ref);
    info!("creating ban: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        target,
        Capability::ServerBansWrite,
    )
    .await
}

pub async fn fetch_by_server(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
) -> Result<Vec<ServerBan>> {
    let url = bans_url(api_url, server_ref);
    info!("fetching bans: {url}");
    fetch_json_authed(client, &url, access_token, Capability::ServerBansRead)
        .await
}

pub async fn delete(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    target: &ServerBanTarget,
) -> Result<()> {
    let mut url = format!("{}/{}", bans_url(api_url, server_ref), target.host);
    if let Some(user_name) = &target.user_name {
        let query = serde_urlencoded::to_string([("user_name", user_name)])
            .expect("strings serialize to a query string");
        url = format!("{url}?{query}");
    }
    info!("deleting ban: {url}");
    delete_authed(client, &url, access_token, Capability::ServerBansWrite).await
}

fn bans_url(api_url: &str, server_ref: &ServerRef) -> String {
    format!(
        "{api_url}/servers/{}/{}/bans",
        server_ref.host, server_ref.id
    )
}
