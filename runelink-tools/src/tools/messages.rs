use runelink_client::requests;
use runelink_types::{
    Message, MessagePageCursor, MessagePagePosition, MessagePageQuery,
    MessageRef, MessageUpdate, NewMessage, ServerThreadRef, TextChannelRef,
    asset::{AssetRef, AssetUrl, WithAssetUrls},
    message::MessageIdempotencyKey,
    metadata::Metadata,
    profile::ProfileRef,
    reaction::{MessageReactions, ReactionCount, ReactionUsersQuery},
    user::UserRef,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{
    Done, UserView,
    attachments::{AttachmentView, asset_ids},
    is_empty, metadata_patch,
    profiles::ProfileView,
};
use crate::{
    Effect, Error, Result, Session, Tool,
    text::{Position, Text, id_on},
};

/// Read messages in a text channel, thread, or DM, the newest ones by default,
/// without marking them as read. Deleted ones have no body. Read
/// attachments with `read_attachment`, or download them from their `url`, which
/// works for a day, for anyone who has it.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadMessages {
    /// From `list_channels`, `get_thread`, `list_dms`, or `list_unread`.
    text_channel_ref: Text<TextChannelRef>,
    /// Get those just before this `message_ref` or RFC 3339 time.
    before: Option<Text<Position>>,
    /// Like `before`, but just after.
    after: Option<Text<Position>>,
    /// Like `before`, but around.
    around: Option<Text<Position>>,
    /// 50 by default, and usually at most 100.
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
    /// Who it is shown as sent by, in place of the author.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<ProfileView>,
    /// Left out if it was deleted.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentView>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<ReactionView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<Text<MessageRef>>,
    /// The thread started from the message.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thread_ref: Option<Text<ServerThreadRef>>,
    #[serde(skip_serializing_if = "is_empty")]
    pub metadata: Option<Metadata>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// When it is shown as sent, in place of `created_at`.
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub displayed_created_at: Option<OffsetDateTime>,
    /// Left out if it didn't change since it was sent.
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub updated_at: Option<OffsetDateTime>,
}

#[derive(Serialize)]
pub struct ReactionView {
    #[serde(flatten)]
    count: ReactionCount,
    /// Whether you are one of them.
    is_own: bool,
}

impl MessageView {
    /// With the URLs of its attachments that are in `urls`.
    fn new(message: Message, urls: &[AssetUrl]) -> Self {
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
            profile: message
                .profile
                .map(|profile| ProfileView::new(host, profile)),
            attachments: message
                .attachments
                .into_iter()
                .map(|asset| AttachmentView::new(host, asset, urls))
                .collect(),
            reactions: message
                .reactions
                .map(reaction_views)
                .unwrap_or_default(),
            metadata: message.metadata,
            created_at: message.created_at,
            displayed_created_at: message.displayed_created_at,
            updated_at: Some(message.updated_at)
                .filter(|updated_at| *updated_at != message.created_at),
        }
    }
}

fn reaction_views(reactions: MessageReactions) -> Vec<ReactionView> {
    let MessageReactions { counts, own, .. } = reactions;
    counts
        .into_iter()
        .map(|count| ReactionView {
            is_own: own.contains(&count.emoji),
            count,
        })
        .collect()
}

impl Tool for ReadMessages {
    const NAME: &'static str = "read_messages";
    const EFFECT: Effect = Effect::Read;
    type Output = Page;

    async fn run(self, session: &Session) -> Result<Page> {
        let position = |name, position| match position {
            Position::Message(message_ref) => {
                id_on(&self.text_channel_ref.0.host, name, message_ref)
                    .map(MessagePagePosition::Message)
            }
            Position::Time(time) => Ok(MessagePagePosition::Time(time)),
        };
        let cursor = match (self.before, self.after, self.around) {
            (None, None, None) => None,
            (Some(Text(before)), None, None) => {
                Some(MessagePageCursor::Before(position("before", before)?))
            }
            (None, Some(Text(after)), None) => {
                Some(MessagePageCursor::After(position("after", after)?))
            }
            (None, None, Some(Text(around))) => {
                Some(MessagePageCursor::Around(position("around", around)?))
            }
            _ => {
                return Err(Error::InvalidArguments(
                    "only one of before, after, and around can be set".into(),
                ));
            }
        };
        let WithAssetUrls {
            content: page,
            urls,
        } = requests::messages::fetch_by_text_channel(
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
            messages: page
                .messages
                .into_iter()
                .rev()
                .map(|message| MessageView::new(message, &urls.asset_urls))
                .collect(),
            has_more_before: page.has_more_before,
            has_more_after: page.has_more_after,
        })
    }
}

/// Get a message and the text channel it is in.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetMessage {
    message_ref: Text<MessageRef>,
}

#[derive(Serialize)]
pub struct FoundMessage {
    text_channel_ref: Text<TextChannelRef>,
    #[serde(flatten)]
    message: MessageView,
}

impl Tool for GetMessage {
    const NAME: &'static str = "get_message";
    const EFFECT: Effect = Effect::Read;
    type Output = FoundMessage;

    async fn run(self, session: &Session) -> Result<FoundMessage> {
        let WithAssetUrls {
            content: message,
            urls,
        } = requests::messages::fetch_by_id(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.message_ref.0,
        )
        .await?;
        Ok(FoundMessage {
            text_channel_ref: Text(TextChannelRef::new(
                message.host.clone(),
                message.text_channel_id,
            )),
            message: MessageView::new(message, &urls.asset_urls),
        })
    }
}

/// Mark a message and all before it in its text channel as read.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MarkRead {
    message_ref: Text<MessageRef>,
    /// Leave those before it as they are, such as for one post in a forum.
    #[serde(default)]
    only_this: bool,
}

impl Tool for MarkRead {
    const NAME: &'static str = "mark_read";
    const EFFECT: Effect = Effect::Update;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        let Session {
            client,
            api_url,
            access_token,
            ..
        } = session;
        let message_ref = &self.message_ref.0;
        if self.only_this {
            requests::read_positions::mark(
                client,
                api_url,
                access_token,
                message_ref,
            )
            .await?;
        } else {
            requests::read_positions::set(
                client,
                api_url,
                access_token,
                message_ref,
            )
            .await?;
        }
        Ok(Done { done: true })
    }
}

/// Send a message in a text channel, thread, or DM, as Markdown.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SendMessage {
    /// From `list_channels`, `get_thread`, `list_dms`, or `list_unread`.
    text_channel_ref: Text<TextChannelRef>,
    /// Can be empty, such as for only attachments.
    body: String,
    /// The `asset_ref`s of files from `upload_attachment`, in order.
    #[serde(default)]
    attachments: Vec<Text<AssetRef>>,
    /// A message in the same text channel.
    reply_to: Option<Text<MessageRef>>,
    /// Data for apps.
    metadata: Option<Metadata>,
    /// A UUID that keeps retries from sending it twice.
    idempotency_key: Option<Text<MessageIdempotencyKey>>,
    /// Who to show it as sent by, from `create_message_profile`. Admins only.
    profile_ref: Option<Text<ProfileRef>>,
    /// When to show it as sent, for a copy of something older. Admins only.
    #[serde(default, with = "time::serde::rfc3339::option")]
    #[schemars(with = "Option<String>")]
    displayed_created_at: Option<OffsetDateTime>,
}

impl Tool for SendMessage {
    const NAME: &'static str = "send_message";
    const EFFECT: Effect = Effect::Create;
    type Output = MessageView;

    async fn run(self, session: &Session) -> Result<MessageView> {
        let host = &self.text_channel_ref.0.host;
        let reply_to = self
            .reply_to
            .map(|Text(message_ref)| id_on(host, "reply_to", message_ref))
            .transpose()?;
        let profile_id = self
            .profile_ref
            .map(|Text(profile_ref)| id_on(host, "profile_ref", profile_ref))
            .transpose()?;
        let message = requests::messages::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.text_channel_ref.0,
            &NewMessage {
                reply_to,
                profile_id,
                displayed_created_at: self.displayed_created_at,
                ..session.new_message(
                    self.body,
                    asset_ids(host, self.attachments)?,
                    self.metadata,
                    self.idempotency_key,
                )
            },
            false,
        )
        .await?;
        Ok(MessageView::new(message, &[]))
    }
}

/// Edit a message you sent.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EditMessage {
    message_ref: Text<MessageRef>,
    /// Its `updated_at`, or its `created_at` if it has none.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    updated_at: OffsetDateTime,
    body: Option<String>,
    /// Replaces all of it. Empty to remove it.
    metadata: Option<Metadata>,
    /// The `asset_ref`s of those to keep and of new ones, in order. Others are
    /// deleted. Left out, all are kept.
    attachments: Option<Vec<Text<AssetRef>>>,
}

impl Tool for EditMessage {
    const NAME: &'static str = "edit_message";
    const EFFECT: Effect = Effect::Destroy;
    type Output = MessageView;

    async fn run(self, session: &Session) -> Result<MessageView> {
        let attachments = self
            .attachments
            .map(|assets| asset_ids(&self.message_ref.0.host, assets))
            .transpose()?;
        let message = requests::messages::update(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.message_ref.0,
            &MessageUpdate {
                body: self.body,
                metadata: metadata_patch(self.metadata),
                attachments,
                expected_updated_at: self.updated_at,
            },
        )
        .await?;
        Ok(MessageView::new(message, &[]))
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

/// React to a message with an emoji.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddReaction {
    message_ref: Text<MessageRef>,
    /// One Unicode emoji.
    emoji: String,
}

impl Tool for AddReaction {
    const NAME: &'static str = "add_reaction";
    const EFFECT: Effect = Effect::Update;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::reactions::set(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.message_ref.0,
            &self.emoji,
            true,
        )
        .await?;
        Ok(Done { done: true })
    }
}

/// Take back your reaction to a message.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveReaction {
    message_ref: Text<MessageRef>,
    emoji: String,
}

impl Tool for RemoveReaction {
    const NAME: &'static str = "remove_reaction";
    const EFFECT: Effect = Effect::Update;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::reactions::set(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.message_ref.0,
            &self.emoji,
            false,
        )
        .await?;
        Ok(Done { done: true })
    }
}

/// List who reacted to a message with an emoji.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListReactionUsers {
    message_ref: Text<MessageRef>,
    /// As `read_messages` gives it.
    emoji: String,
    /// The `next_after` of the page before.
    after: Option<Text<UserRef>>,
    /// 50 by default, and usually at most 100.
    #[schemars(range(min = 1))]
    limit: Option<u32>,
}

#[derive(Serialize)]
pub struct ReactionUsers {
    users: Vec<UserView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    next_after: Option<Text<UserRef>>,
}

impl Tool for ListReactionUsers {
    const NAME: &'static str = "list_reaction_users";
    const EFFECT: Effect = Effect::Read;
    type Output = ReactionUsers;

    async fn run(self, session: &Session) -> Result<ReactionUsers> {
        let page = requests::reactions::fetch_users(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.message_ref.0,
            &self.emoji,
            &ReactionUsersQuery {
                after: self.after.map(|after| after.0),
                limit: self.limit,
            },
        )
        .await?;
        Ok(ReactionUsers {
            users: page.users.into_iter().map(Into::into).collect(),
            next_after: page.next.map(Text),
        })
    }
}
