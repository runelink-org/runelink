use runelink_client::requests;
use runelink_types::{
    MessageRef, NewServerThread, ServerChannelRef, ServerThread,
    ServerThreadPageCursor, ServerThreadPageQuery, ServerThreadRef,
    TextChannelRef,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::OffsetDateTime;

use super::UserView;
use crate::{Effect, Result, Session, Tool, text::Text};

/// List the threads in a text channel or the posts in a forum, most recently
/// active first.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListThreads {
    /// From `list_channels` or `list_unread`.
    channel_ref: Text<ServerChannelRef>,
    /// Only threads with this text in their title.
    title: Option<String>,
    /// Include archived threads, which are closed until someone sends a
    /// message in them.
    #[serde(default)]
    include_archived: bool,
    /// The `next_cursor` of the page before, to get the next one.
    #[schemars(with = "Option<Map<String, Value>>")]
    cursor: Option<ServerThreadPageCursor>,
}

#[derive(Serialize)]
pub struct Page {
    threads: Vec<ThreadView>,
    /// Left out on the last page.
    #[serde(skip_serializing_if = "Option::is_none")]
    next_cursor: Option<ServerThreadPageCursor>,
}

#[derive(Serialize)]
pub struct ThreadView {
    thread_ref: Text<ServerThreadRef>,
    title: String,
    /// The text channel that holds its messages.
    text_channel_ref: Text<TextChannelRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    creator: Option<UserView>,
    /// The message it started from, or the post itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    starter_message: Option<StarterMessage>,
    /// How many messages it has, not counting the starter.
    message_count: u32,
    #[serde(with = "time::serde::rfc3339")]
    latest_activity_at: OffsetDateTime,
    is_archived: bool,
}

#[derive(Serialize)]
pub struct StarterMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    message_ref: Option<Text<MessageRef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    author: Option<UserView>,
    /// Left out if it was deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
}

impl From<ServerThread> for ThreadView {
    fn from(thread: ServerThread) -> Self {
        Self {
            thread_ref: Text(thread.to_ref()),
            title: thread.display_title(),
            text_channel_ref: Text(thread.text_channel_ref()),
            message_count: thread.message_count,
            latest_activity_at: thread
                .latest_message
                .map_or(thread.created_at, |message| message.created_at),
            is_archived: thread.is_archived(),
            starter_message: thread.starter_preview.map(|preview| {
                StarterMessage {
                    message_ref: thread
                        .starter_message_id
                        .map(|id| Text(MessageRef::new(thread.host, id))),
                    body: preview.content.body().map(Into::into),
                    author: preview.author.map(Into::into),
                }
            }),
            creator: thread.creator.map(Into::into),
        }
    }
}

impl Tool for ListThreads {
    const NAME: &'static str = "list_threads";
    const EFFECT: Effect = Effect::Read;
    type Output = Page;

    async fn run(self, session: &Session) -> Result<Page> {
        let page = requests::threads::fetch_by_channel(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.channel_ref.0,
            &ServerThreadPageQuery {
                title: self.title,
                archived: (!self.include_archived).then_some(false),
                after_time: self.cursor.map(|cursor| cursor.after_time),
                after_id: self.cursor.map(|cursor| cursor.after_id),
                ..Default::default()
            },
        )
        .await?;
        Ok(Page {
            threads: page.threads.into_iter().map(Into::into).collect(),
            next_cursor: page.next,
        })
    }
}

/// Get a thread or post, such as the one started from a message. Its
/// `text_channel_ref` holds its messages.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetThread {
    thread_ref: Text<ServerThreadRef>,
}

impl Tool for GetThread {
    const NAME: &'static str = "get_thread";
    const EFFECT: Effect = Effect::Read;
    type Output = ThreadView;

    async fn run(self, session: &Session) -> Result<ThreadView> {
        let thread = requests::threads::fetch_by_id(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.thread_ref.0,
        )
        .await?;
        Ok(thread.into())
    }
}

/// Start a thread from a message in a text channel, or create a post in a
/// forum.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateThread {
    /// From `list_channels` or `list_unread`.
    channel_ref: Text<ServerChannelRef>,
    /// The message to start the thread from, except in a forum.
    starter_message_ref: Option<Text<MessageRef>>,
    /// Needed in a forum.
    title: Option<String>,
    /// The post in a forum, or the first message to send in the thread, as
    /// Markdown.
    body: Option<String>,
}

impl Tool for CreateThread {
    const NAME: &'static str = "create_thread";
    const EFFECT: Effect = Effect::Create;
    type Output = ThreadView;

    async fn run(self, session: &Session) -> Result<ThreadView> {
        let message = self.body.map(|body| session.new_message(body));
        let (starter_message, first_message) = match self.starter_message_ref {
            Some(_) => (None, message),
            None => (message, None),
        };
        let created = requests::threads::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.channel_ref.0,
            &NewServerThread {
                starter_message_id: self
                    .starter_message_ref
                    .map(|message_ref| message_ref.0.id),
                starter_message,
                title: self.title,
                metadata: None,
                first_message,
            },
        )
        .await?;
        Ok(created.thread.into())
    }
}
