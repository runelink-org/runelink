use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    channel::ServerChannelRef,
    server::ServerRef,
    thread::{
        CreatedServerThread, NewServerThread, ServerThread, ServerThreadPage,
        ServerThreadPageQuery, ServerThreadRef, ServerThreadUpdate,
    },
};

use crate::error::Result;

use super::{
    delete_authed, fetch_json_authed, patch_json_authed, post_empty_authed,
    post_json_authed,
};

/// Start a thread beneath a channel, with its first message if there is one,
/// or a post with its starter message.
pub async fn create(
    client: &Client,
    api_url: &str,
    access_token: &str,
    channel_ref: &ServerChannelRef,
    new_thread: &NewServerThread,
) -> Result<CreatedServerThread> {
    let url = format!(
        "{api_url}/channels/{}/{}/threads",
        channel_ref.host, channel_ref.id
    );
    info!("creating thread: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        new_thread,
        Capability::ThreadsCreate,
    )
    .await
}

/// A server's threads that aren't archived, leaving out posts, which
/// [`fetch_by_channel`] lists.
pub async fn fetch_by_server(
    client: &Client,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
) -> Result<Vec<ServerThread>> {
    let url = format!(
        "{api_url}/servers/{}/{}/threads",
        server_ref.host, server_ref.id
    );
    info!("fetching threads by server: {url}");
    fetch_json_authed(client, &url, access_token, Capability::ThreadsRead).await
}

/// A page of a channel's threads, sorted and filtered as `page` says.
pub async fn fetch_by_channel(
    client: &Client,
    api_url: &str,
    access_token: &str,
    channel_ref: &ServerChannelRef,
    page: &ServerThreadPageQuery,
) -> Result<ServerThreadPage> {
    let query = serde_urlencoded::to_string(page)
        .expect("thread page queries serialize to a query string");
    let url = format!(
        "{api_url}/channels/{}/{}/threads?{query}",
        channel_ref.host, channel_ref.id
    );
    info!("fetching threads by channel: {url}");
    fetch_json_authed(client, &url, access_token, Capability::ThreadsRead).await
}

pub async fn fetch_by_id(
    client: &Client,
    api_url: &str,
    access_token: &str,
    thread_ref: &ServerThreadRef,
) -> Result<ServerThread> {
    let url =
        format!("{api_url}/threads/{}/{}", thread_ref.host, thread_ref.id);
    info!("fetching thread: {url}");
    fetch_json_authed(client, &url, access_token, Capability::ThreadsRead).await
}

/// Edit, archive, or reopen a thread.
pub async fn update(
    client: &Client,
    api_url: &str,
    access_token: &str,
    thread_ref: &ServerThreadRef,
    update: &ServerThreadUpdate,
) -> Result<ServerThread> {
    let url =
        format!("{api_url}/threads/{}/{}", thread_ref.host, thread_ref.id);
    info!("updating thread: {url}");
    patch_json_authed(
        client,
        &url,
        access_token,
        update,
        Capability::ThreadsUpdate,
    )
    .await
}

pub async fn delete(
    client: &Client,
    api_url: &str,
    access_token: &str,
    thread_ref: &ServerThreadRef,
) -> Result<()> {
    let url =
        format!("{api_url}/threads/{}/{}", thread_ref.host, thread_ref.id);
    info!("deleting thread: {url}");
    delete_authed(client, &url, access_token, Capability::ThreadsDelete).await
}

/// Join a thread, which it shows in the user's read states.
pub async fn join(
    client: &Client,
    api_url: &str,
    access_token: &str,
    thread_ref: &ServerThreadRef,
) -> Result<()> {
    let url = format!(
        "{api_url}/threads/{}/{}/join",
        thread_ref.host, thread_ref.id
    );
    info!("joining thread: {url}");
    post_empty_authed(
        client,
        &url,
        access_token,
        Capability::ThreadMembershipsWrite,
    )
    .await
}

pub async fn leave(
    client: &Client,
    api_url: &str,
    access_token: &str,
    thread_ref: &ServerThreadRef,
) -> Result<()> {
    let url = format!(
        "{api_url}/threads/{}/{}/leave",
        thread_ref.host, thread_ref.id
    );
    info!("leaving thread: {url}");
    post_empty_authed(
        client,
        &url,
        access_token,
        Capability::ThreadMembershipsWrite,
    )
    .await
}
