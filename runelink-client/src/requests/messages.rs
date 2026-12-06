use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    channel::TextChannelRef,
    message::{Message, MessagePage, MessagePageQuery, MessageRef, NewMessage},
};

use crate::error::Result;

use super::{delete_authed, fetch_json_authed, post_json_authed};

pub async fn create(
    client: &Client,
    api_url: &str,
    access_token: &str,
    text_channel_ref: &TextChannelRef,
    new_message: &NewMessage,
) -> Result<Message> {
    let url = format!(
        "{api_url}/text_channels/{}/{}/messages",
        text_channel_ref.host, text_channel_ref.id
    );
    info!("creating message: {url}");
    post_json_authed::<NewMessage, Message>(
        client,
        &url,
        access_token,
        new_message,
        Capability::MessagesCreate,
    )
    .await
}

pub async fn fetch_by_text_channel(
    client: &Client,
    api_url: &str,
    access_token: &str,
    text_channel_ref: &TextChannelRef,
    page: MessagePageQuery,
) -> Result<MessagePage> {
    let mut url = format!(
        "{api_url}/text_channels/{}/{}/messages",
        text_channel_ref.host, text_channel_ref.id
    );
    // From the page's wire fields, encoded, since a time's offset has a `+`
    let mut query = url::form_urlencoded::Serializer::new(String::new());
    if let serde_json::Value::Object(fields) = serde_json::to_value(page)? {
        for (name, value) in fields {
            match value {
                serde_json::Value::String(value) => {
                    query.append_pair(&name, &value)
                }
                value => query.append_pair(&name, &value.to_string()),
            };
        }
    }
    let query = query.finish();
    if !query.is_empty() {
        url = format!("{url}?{query}");
    }
    info!("fetching messages by channel: {url}");
    fetch_json_authed::<MessagePage>(
        client,
        &url,
        access_token,
        Capability::MessagesRead,
    )
    .await
}

pub async fn fetch_by_id(
    client: &Client,
    api_url: &str,
    access_token: &str,
    message_ref: &MessageRef,
) -> Result<Message> {
    let url =
        format!("{api_url}/messages/{}/{}", message_ref.host, message_ref.id);
    info!("fetching message: {url}");
    fetch_json_authed::<Message>(
        client,
        &url,
        access_token,
        Capability::MessagesRead,
    )
    .await
}

pub async fn delete(
    client: &Client,
    api_url: &str,
    access_token: &str,
    message_ref: &MessageRef,
) -> Result<()> {
    let url =
        format!("{api_url}/messages/{}/{}", message_ref.host, message_ref.id);
    info!("deleting message: {url}");
    delete_authed(client, &url, access_token, Capability::MessagesDelete).await
}

pub async fn update(
    client: &Client,
    api_url: &str,
    access_token: &str,
    message_ref: &MessageRef,
    update: &runelink_types::message::MessageUpdate,
) -> Result<Message> {
    let url =
        format!("{api_url}/messages/{}/{}", message_ref.host, message_ref.id);
    super::patch_json_authed(
        client,
        &url,
        access_token,
        update,
        Capability::MessagesUpdate,
    )
    .await
}
