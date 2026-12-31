use log::info;
use reqwest::Client;
use runelink_types::{capability::Capability, message::MessageRef};

use crate::error::Result;

use super::{delete_authed, path_segment, put_empty_authed};

fn url(api_url: &str, message_ref: &MessageRef, emoji: &str) -> String {
    format!(
        "{api_url}/messages/{}/{}/reactions/{}",
        message_ref.host,
        message_ref.id,
        path_segment(emoji)
    )
}

/// React to a message with an emoji.
pub async fn create(
    client: &Client,
    api_url: &str,
    access_token: &str,
    message_ref: &MessageRef,
    emoji: &str,
) -> Result<()> {
    let url = url(api_url, message_ref, emoji);
    info!("creating reaction: {url}");
    put_empty_authed(client, &url, access_token, Capability::ReactionsWrite)
        .await
}

/// Take a reaction back.
pub async fn delete(
    client: &Client,
    api_url: &str,
    access_token: &str,
    message_ref: &MessageRef,
    emoji: &str,
) -> Result<()> {
    let url = url(api_url, message_ref, emoji);
    info!("deleting reaction: {url}");
    delete_authed(client, &url, access_token, Capability::ReactionsWrite).await
}
