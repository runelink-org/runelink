use log::info;
use reqwest::Client;
use runelink_types::{capability::Capability, message::MessageRef};

use crate::error::Result;

use super::{delete_authed, path_segment, put_empty_authed};

/// React to a message with an emoji, or take that back.
pub async fn set(
    client: &Client,
    api_url: &str,
    access_token: &str,
    message_ref: &MessageRef,
    emoji: &str,
    reacted: bool,
) -> Result<()> {
    let url = format!(
        "{api_url}/messages/{}/{}/reactions/{}",
        message_ref.host,
        message_ref.id,
        path_segment(emoji)
    );
    let capability = Capability::ReactionsWrite;
    info!("setting reaction to {reacted}: {url}");
    if reacted {
        put_empty_authed(client, &url, access_token, capability).await
    } else {
        delete_authed(client, &url, access_token, capability).await
    }
}
