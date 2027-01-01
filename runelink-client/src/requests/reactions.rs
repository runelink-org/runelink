use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    message::MessageRef,
    reaction::{ReactionUsersPage, ReactionUsersQuery},
};

use crate::error::Result;

use super::{delete_authed, fetch_json_authed, path_segment, put_empty_authed};

fn reactions_url(
    api_url: &str,
    message_ref: &MessageRef,
    emoji: &str,
) -> String {
    let MessageRef { host, id, .. } = message_ref;
    let emoji = path_segment(emoji);
    format!("{api_url}/messages/{host}/{id}/reactions/{emoji}")
}

/// A page of the users who reacted to a message with an emoji.
pub async fn fetch_users(
    client: &Client,
    api_url: &str,
    access_token: &str,
    message_ref: &MessageRef,
    emoji: &str,
    page: &ReactionUsersQuery,
) -> Result<ReactionUsersPage> {
    let after = page.after.as_ref().map(ToString::to_string);
    let limit = page.limit.map(|limit| limit.to_string());
    let query =
        serde_urlencoded::to_string([("after", after), ("limit", limit)])
            .expect("reaction user queries serialize to a query string");
    let url = reactions_url(api_url, message_ref, emoji);
    let url = match query.as_str() {
        "" => url,
        query => format!("{url}?{query}"),
    };
    info!("fetching who reacted: {url}");
    fetch_json_authed(client, &url, access_token, Capability::ReactionsRead)
        .await
}

/// React to a message with an emoji, or take that back.
pub async fn set(
    client: &Client,
    api_url: &str,
    access_token: &str,
    message_ref: &MessageRef,
    emoji: &str,
    reacted: bool,
) -> Result<()> {
    let url = reactions_url(api_url, message_ref, emoji);
    let capability = Capability::ReactionsWrite;
    info!("setting reaction to {reacted}: {url}");
    if reacted {
        put_empty_authed(client, &url, access_token, capability).await
    } else {
        delete_authed(client, &url, access_token, capability).await
    }
}
