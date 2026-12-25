use runelink_client::requests;
use runelink_types::{
    Message, MessagePageCursor, MessagePageQuery, MessageRef, MessageUpdate,
    NewMessage, ServerThreadRef, TextChannelRef,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::UserView;
use crate::{
    Effect, Error, Result, Session, Tool,
    text::{Position, Text},
};

/// Read messages in a text channel, thread, or DM, the newest ones by default.
/// This doesn't mark them as read. Deleted messages have no body.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadMessages {
    /// From `list_channels`, `get_thread`, `list_dms`, or `list_unread`.
    text_channel_ref: Text<TextChannelRef>,
    /// Get the messages just before this `message_ref` or RFC 3339 time.
    before: Option<Text<Position>>,
    /// Get the messages just after this `message_ref` or RFC 3339 time.
    after: Option<Text<Position>>,
    /// Get the messages around this `message_ref` or RFC 3339 time.
    around: Option<Text<Position>>,
    /// The most messages to get, 50 by default. Hosts usually allow up to 100.
    #[schemars(range(min = 1))]
    limit: Option<u32>,
}

#[derive(Serialize)]
pub struct Page {
    /// Oldest first.
    messages: Vec<MessageView>,
    has_more_before: bool,
    has_more_after: bool,
}

#[derive(Serialize)]
pub struct MessageView {
    pub message_ref: Text<MessageRef>,
    /// Left out if they were deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<UserView>,
    /// Left out if it was deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<Text<MessageRef>>,
    /// The thread started from the message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_ref: Option<Text<ServerThreadRef>>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub edited_at: Option<OffsetDateTime>,
}

impl From<Message> for MessageView {
    fn from(message: Message) -> Self {
        let host = &message.host;
        Self {
            message_ref: Text(message.to_ref()),
            body: message.content.body().map(Into::into),
            reply_to: message
                .reply_to
                .map(|id| Text(MessageRef::new(host.clone(), id))),
            thread_ref: message
                .thread_id
                .map(|id| Text(ServerThreadRef::new(host.clone(), id))),
            author: message.author.map(Into::into),
            created_at: message.created_at,
            edited_at: message.edited_at,
        }
    }
}

impl Tool for ReadMessages {
    const NAME: &'static str = "read_messages";
    const EFFECT: Effect = Effect::Read;
    type Output = Page;

    async fn run(self, session: &Session) -> Result<Page> {
        let cursor = match (self.before, self.after, self.around) {
            (None, None, None) => None,
            (Some(Text(before)), None, None) => {
                Some(MessagePageCursor::Before(before.0))
            }
            (None, Some(Text(after)), None) => {
                Some(MessagePageCursor::After(after.0))
            }
            (None, None, Some(Text(around))) => {
                Some(MessagePageCursor::Around(around.0))
            }
            _ => {
                return Err(Error::InvalidArguments(
                    "only one of before, after, and around can be set".into(),
                ));
            }
        };
        let page = requests::messages::fetch_by_text_channel(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.text_channel_ref.0,
            MessagePageQuery {
                cursor,
                limit: self.limit,
            },
        )
        .await?;
        Ok(Page {
            messages: page.messages.into_iter().rev().map(Into::into).collect(),
            has_more_before: page.has_more_before,
            has_more_after: page.has_more_after,
        })
    }
}

/// Mark a message and every message before it in its text channel as read,
/// for all of the user's apps.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarkRead {
    message_ref: Text<MessageRef>,
}

#[derive(Serialize)]
pub struct Done {
    done: bool,
}

impl Tool for MarkRead {
    const NAME: &'static str = "mark_read";
    const EFFECT: Effect = Effect::Update;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::read_positions::set(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.message_ref.0,
        )
        .await?;
        Ok(Done { done: true })
    }
}

/// Send a message in a text channel, thread, or DM, as Markdown.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SendMessage {
    /// From `list_channels`, `get_thread`, `list_dms`, or `list_unread`.
    text_channel_ref: Text<TextChannelRef>,
    body: String,
    /// The message to reply to, in the same text channel.
    reply_to: Option<Text<MessageRef>>,
}

impl Tool for SendMessage {
    const NAME: &'static str = "send_message";
    const EFFECT: Effect = Effect::Create;
    type Output = MessageView;

    async fn run(self, session: &Session) -> Result<MessageView> {
        let message = requests::messages::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.text_channel_ref.0,
            &NewMessage {
                reply_to: self.reply_to.map(|message_ref| message_ref.0.id),
                ..session.new_message(self.body)
            },
            false,
        )
        .await?;
        Ok(message.into())
    }
}

/// Replace the body of a message you sent.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditMessage {
    message_ref: Text<MessageRef>,
    body: String,
}

impl Tool for EditMessage {
    const NAME: &'static str = "edit_message";
    const EFFECT: Effect = Effect::Destroy;
    type Output = MessageView;

    async fn run(self, session: &Session) -> Result<MessageView> {
        let message_ref = &self.message_ref.0;
        let message = requests::messages::fetch_by_id(
            &session.client,
            &session.api_url,
            &session.access_token,
            message_ref,
        )
        .await?;
        let message = requests::messages::update(
            &session.client,
            &session.api_url,
            &session.access_token,
            message_ref,
            &MessageUpdate {
                body: Some(self.body),
                metadata: None,
                expected_updated_at: message.updated_at,
            },
        )
        .await?;
        Ok(message.into())
    }
}

/// Delete a message.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteMessage {
    message_ref: Text<MessageRef>,
}

impl Tool for DeleteMessage {
    const NAME: &'static str = "delete_message";
    const EFFECT: Effect = Effect::Destroy;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::messages::delete(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.message_ref.0,
        )
        .await?;
        Ok(Done { done: true })
    }
}
