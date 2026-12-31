use std::collections::HashSet;

use futures_util::try_join;
use runelink_client::requests;
use runelink_types::{
    MessageRef, NewMessage, NewServerThread, ServerChannelRef, ServerRef,
    ServerThread, ServerThreadPageCursor, ServerThreadPageQuery,
    ServerThreadRef, ServerThreadSort, ServerThreadUpdate, SortDirection,
    TextChannelRef, asset::AssetRef, message::MessageIdempotencyKey,
    metadata::Metadata, profile::ProfileRef,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use time::OffsetDateTime;

use super::{
    Done, UserView, attachments::asset_ids, is_empty, metadata_patch,
    profiles::ProfileView, text_patch,
};
use crate::{
    Effect, Error, Result, Session, Tool,
    text::{Text, id_on},
};

/// List the threads in a text channel or the posts in a forum, most recently
/// active first by default. `get_message` gives any attachments of a
/// `starter_message`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListThreads {
    channel_ref: Text<ServerChannelRef>,
    /// Text in the title.
    title: Option<String>,
    /// Text in the creator's username or the name that others see for them,
    /// which a server profile or a post's profile can change. Text with an `@`
    /// always finds them by their `name@host`.
    creator: Option<String>,
    /// Only those you joined, or only those you didn't.
    joined: Option<bool>,
    /// Archived ones, which are closed until someone writes in them, are left
    /// out by default.
    archived: Option<Archived>,
    /// `latest_activity` by default.
    #[schemars(
        with = "Option<String>",
        extend("enum" = ["latest_activity", "created"])
    )]
    sort: Option<ServerThreadSort>,
    #[serde(default)]
    oldest_first: bool,
    /// Those with messages you haven't read before the others. One read
    /// between pages is listed again.
    #[serde(default)]
    unread_first: bool,
    #[schemars(range(min = 1))]
    limit: Option<u32>,
    /// The `next_cursor` of the page before. Keep the other arguments the
    /// same.
    #[schemars(with = "Option<Map<String, Value>>")]
    cursor: Option<ServerThreadPageCursor>,
}

#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Archived {
    Include,
    Only,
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
    /// The channel it is beneath.
    channel_ref: Text<ServerChannelRef>,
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
    #[serde(skip_serializing_if = "is_empty")]
    metadata: Option<Metadata>,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

#[derive(Serialize)]
pub struct StarterMessage {
    #[serde(skip_serializing_if = "Option::is_none")]
    message_ref: Option<Text<MessageRef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    author: Option<UserView>,
    /// Who it is shown as sent by, in place of the author.
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<ProfileView>,
    /// Left out if it was deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    body: Option<String>,
}

impl From<ServerThread> for ThreadView {
    fn from(thread: ServerThread) -> Self {
        Self {
            thread_ref: Text(thread.to_ref()),
            channel_ref: Text(ServerChannelRef::new(
                thread.host.clone(),
                thread.parent_channel_id,
            )),
            title: thread.display_title(),
            text_channel_ref: Text(thread.text_channel_ref()),
            message_count: thread.message_count,
            latest_activity_at: thread
                .latest_message
                .map_or(thread.created_at, |message| message.created_at),
            is_archived: thread.is_archived(),
            metadata: thread.metadata,
            updated_at: thread.updated_at,
            starter_message: thread.starter_preview.map(|preview| {
                StarterMessage {
                    profile: preview
                        .profile
                        .map(|profile| ProfileView::new(&thread.host, profile)),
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
                sort: self.sort.unwrap_or_default(),
                direction: match self.oldest_first {
                    true => SortDirection::Ascending,
                    false => SortDirection::Descending,
                },
                unread_first: self.unread_first,
                title: self.title,
                creator: self.creator,
                joined: self.joined,
                limit: self.limit,
                archived: match self.archived {
                    None => Some(false),
                    Some(Archived::Include) => None,
                    Some(Archived::Only) => Some(true),
                },
                after_time: self.cursor.map(|cursor| cursor.after_time),
                after_id: self.cursor.map(|cursor| cursor.after_id),
                after_unread: self
                    .cursor
                    .is_some_and(|cursor| cursor.after_unread),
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

/// List the threads you joined in a server, except archived ones and posts in
/// forums, which `list_threads` gives.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListJoinedThreads {
    server_ref: Text<ServerRef>,
}

impl Tool for ListJoinedThreads {
    const NAME: &'static str = "list_joined_threads";
    const EFFECT: Effect = Effect::Read;
    type Output = Vec<ThreadView>;

    async fn run(self, session: &Session) -> Result<Vec<ThreadView>> {
        let Session {
            client,
            api_url,
            access_token,
            ..
        } = session;
        let (threads, positions) = try_join!(
            requests::threads::fetch_by_server(
                client,
                api_url,
                access_token,
                &self.server_ref.0,
            ),
            requests::read_positions::fetch_all(client, api_url, access_token),
        )?;
        let joined: HashSet<_> = positions
            .into_iter()
            .map(|position| position.text_channel_ref)
            .collect();
        Ok(threads
            .into_iter()
            .filter(|thread| joined.contains(&thread.text_channel_ref()))
            .map(Into::into)
            .collect())
    }
}

/// Get a thread or post. Its messages are in its `text_channel_ref`, and
/// `get_message` gives any attachments of its `starter_message`.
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
    channel_ref: Text<ServerChannelRef>,
    /// The message to start from, except in a forum.
    starter_message_ref: Option<Text<MessageRef>>,
    /// Needed in a forum.
    title: Option<String>,
    /// The post, or the first message in the thread, as Markdown.
    body: Option<String>,
    /// The `asset_ref`s of files from `upload_attachment`, in order, for the
    /// message that `body` sends.
    #[serde(default)]
    attachments: Vec<Text<AssetRef>>,
    /// Data for apps.
    metadata: Option<Metadata>,
    /// Data for apps on the message that `body` sends.
    message_metadata: Option<Metadata>,
    /// A UUID that keeps retries from sending `body` twice.
    idempotency_key: Option<Text<MessageIdempotencyKey>>,
    /// Who to show `body` as sent by, from `create_message_profile`. Admins
    /// only.
    profile_ref: Option<Text<ProfileRef>>,
    /// When to show `body` as sent, for a copy of something older. Admins
    /// only.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    displayed_created_at: Option<OffsetDateTime>,
}

impl Tool for CreateThread {
    const NAME: &'static str = "create_thread";
    const EFFECT: Effect = Effect::Create;
    type Output = ThreadView;

    async fn run(self, session: &Session) -> Result<ThreadView> {
        if self.body.is_none()
            && (!self.attachments.is_empty()
                || self.message_metadata.is_some()
                || self.idempotency_key.is_some()
                || self.profile_ref.is_some()
                || self.displayed_created_at.is_some())
        {
            return Err(Error::InvalidArguments(
                "attachments, message_metadata, idempotency_key, profile_ref, \
                 and displayed_created_at need a body"
                    .into(),
            ));
        }
        let host = &self.channel_ref.0.host;
        let profile_id = self
            .profile_ref
            .map(|Text(profile_ref)| id_on(host, "profile_ref", profile_ref))
            .transpose()?;
        let attachments = asset_ids(host, self.attachments)?;
        let message = self.body.map(|body| NewMessage {
            profile_id,
            displayed_created_at: self.displayed_created_at,
            ..session.new_message(
                body,
                attachments,
                self.message_metadata,
                self.idempotency_key,
            )
        });
        let starter_message_id = self
            .starter_message_ref
            .map(|Text(message_ref)| {
                id_on(host, "starter_message_ref", message_ref)
            })
            .transpose()?;
        let (starter_message, first_message) = match starter_message_id {
            Some(_) => (None, message),
            None => (message, None),
        };
        let created = requests::threads::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.channel_ref.0,
            &NewServerThread {
                starter_message_id,
                starter_message,
                title: self.title.filter(|text| !text.is_empty()),
                metadata: self.metadata,
                first_message,
            },
        )
        .await?;
        Ok(created.thread.into())
    }
}

/// Edit, archive, or reopen a thread or post. Its creator and server admins
/// only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateThread {
    thread_ref: Text<ServerThreadRef>,
    /// From `get_thread` or `list_threads`.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    updated_at: OffsetDateTime,
    /// Empty to go by the message it started from, except in a forum.
    title: Option<String>,
    is_archived: Option<bool>,
    /// Replaces all of it. Empty to remove it.
    metadata: Option<Metadata>,
}

impl Tool for UpdateThread {
    const NAME: &'static str = "update_thread";
    const EFFECT: Effect = Effect::Destroy;
    type Output = ThreadView;

    async fn run(self, session: &Session) -> Result<ThreadView> {
        let thread = requests::threads::update(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.thread_ref.0,
            &ServerThreadUpdate {
                expected_updated_at: self.updated_at,
                title: text_patch(self.title),
                metadata: metadata_patch(self.metadata),
                archived: self.is_archived,
            },
        )
        .await?;
        Ok(thread.into())
    }
}

/// Delete a thread or post and its messages for good. Server admins only,
/// except for your own posts.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteThread {
    thread_ref: Text<ServerThreadRef>,
}

impl Tool for DeleteThread {
    const NAME: &'static str = "delete_thread";
    const EFFECT: Effect = Effect::Destroy;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::threads::delete(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.thread_ref.0,
        )
        .await?;
        Ok(Done { done: true })
    }
}

/// Join a thread or post, so that `list_unread` includes it. Sending a message
/// in it does so too.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JoinThread {
    thread_ref: Text<ServerThreadRef>,
}

impl Tool for JoinThread {
    const NAME: &'static str = "join_thread";
    const EFFECT: Effect = Effect::Update;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::threads::join(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.thread_ref.0,
        )
        .await?;
        Ok(Done { done: true })
    }
}

/// Leave a thread or post, which forgets what you read in it.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct LeaveThread {
    thread_ref: Text<ServerThreadRef>,
}

impl Tool for LeaveThread {
    const NAME: &'static str = "leave_thread";
    const EFFECT: Effect = Effect::Destroy;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::threads::leave(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.thread_ref.0,
        )
        .await?;
        Ok(Done { done: true })
    }
}
