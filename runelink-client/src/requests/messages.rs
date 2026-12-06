use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    channel::TextChannelRef,
    message::{Message, MessagePage, MessagePageQuery, MessageRef, NewMessage},
};

use crate::error::Result;

use super::{delete_authed, fetch_json_authed, post_json_authed};

/// Send a message. With `mark_read`, the author's home host also tries to
/// move their read position to it, which only logs a failure, and may finish
/// after replying for a message on another host.
pub async fn create(
    client: &Client,
    api_url: &str,
    access_token: &str,
    text_channel_ref: &TextChannelRef,
    new_message: &NewMessage,
    mark_read: bool,
) -> Result<Message> {
    let mut url = format!(
        "{api_url}/text_channels/{}/{}/messages",
        text_channel_ref.host, text_channel_ref.id
    );
    if mark_read {
        url.push_str("?mark_read=true");
    }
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
    let query = page_query(page);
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

/// The page's wire fields, encoded, since a time's offset has a `+`.
fn page_query(page: MessagePageQuery) -> String {
    serde_urlencoded::to_string(page)
        .expect("message page queries serialize to a query string")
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

#[cfg(test)]
mod tests {
    use runelink_types::message::{MessagePageCursor, MessagePagePosition};
    use time::{OffsetDateTime, UtcOffset};

    use super::*;

    #[test]
    fn page_queries_encode_times() {
        let time = OffsetDateTime::from_unix_timestamp(1_767_225_600)
            .unwrap()
            .to_offset(UtcOffset::from_hms(9, 0, 0).unwrap());
        let page = MessagePageQuery {
            cursor: Some(MessagePageCursor::After(MessagePagePosition::Time(
                time,
            ))),
            limit: Some(5),
        };
        assert_eq!(
            page_query(page),
            "after_time=2026-01-01T09%3A00%3A00%2B09%3A00&limit=5"
        );
        assert_eq!(page_query(MessagePageQuery::default()), "");
    }
}
