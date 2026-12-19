use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    channel::TextChannelRef,
    message::MessageRef,
    read_position::{ReadPosition, ReadPositionSummary},
};

use crate::error::Result;

use super::{fetch_json_authed, post_json_authed};

/// The authenticated user's read positions in every text channel of the
/// servers and DM channels they are in, leaving out those on hosts that can't
/// be reached.
pub async fn fetch_all(
    client: &Client,
    api_url: &str,
    access_token: &str,
) -> Result<Vec<ReadPositionSummary>> {
    let url = format!("{api_url}/read_positions");
    info!("fetching read positions: {url}");
    fetch_json_authed(client, &url, access_token, Capability::ReadPositionsRead)
        .await
}

/// The authenticated user's read position in a text channel.
pub async fn fetch_by_text_channel(
    client: &Client,
    api_url: &str,
    access_token: &str,
    text_channel_ref: &TextChannelRef,
) -> Result<ReadPositionSummary> {
    let url = format!(
        "{api_url}/text_channels/{}/{}/read_position",
        text_channel_ref.host, text_channel_ref.id
    );
    info!("fetching read position: {url}");
    fetch_json_authed(client, &url, access_token, Capability::ReadPositionsRead)
        .await
}

/// Move the authenticated user's read position to a message, unless it is
/// already past it. Returns where the position ends up.
pub async fn set(
    client: &Client,
    api_url: &str,
    access_token: &str,
    message_ref: &MessageRef,
) -> Result<ReadPosition> {
    let url = format!(
        "{api_url}/messages/{}/{}/read",
        message_ref.host, message_ref.id
    );
    info!("marking message read: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        &(),
        Capability::ReadPositionsWrite,
    )
    .await
}

/// Mark a message read on its own, unless the authenticated user's read
/// position is already past it. Returns where the position ends up.
pub async fn mark(
    client: &Client,
    api_url: &str,
    access_token: &str,
    message_ref: &MessageRef,
) -> Result<ReadPosition> {
    let url = format!(
        "{api_url}/messages/{}/{}/read_mark",
        message_ref.host, message_ref.id
    );
    info!("marking message read on its own: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        &(),
        Capability::ReadPositionsWrite,
    )
    .await
}
