use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::{
    channel::TextChannelRef,
    message::MessageId,
    user::{User, UserRef},
};

/// A message can have at most this many different emoji.
pub const MAX_MESSAGE_EMOJI: u32 = 20;

/// The reactions to a message.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageReactions {
    /// How many users reacted with each emoji, in the order of the oldest
    /// reaction that each still has.
    pub counts: Vec<ReactionCount>,
    /// The emoji that the user who asked reacted with. Updates are the same
    /// for everyone, so they leave it out and have `changes` instead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub own: Vec<String>,
    /// When someone last reacted or took a reaction back. Replies and updates
    /// may arrive out of order, so clients keep the later ones. Deleting an
    /// account removes its reactions without changing this, so on a tie, they
    /// keep the one that arrived last. The Unix epoch if no one ever reacted.
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReactionCount {
    pub emoji: String,
    pub count: u32,
}

/// Which of the users who reacted to a message with an emoji to get. They are
/// in the order of their names, so pages stay in order as people react.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReactionUsersQuery {
    /// Continue after this user, as a page's `next` says. They don't need to
    /// react to the message anymore.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after: Option<UserRef>,
    /// At most this many users, which must be at least 1. Without it, the
    /// message's host picks a default, and it lowers limits above its maximum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// A page of the users who reacted to a message with an emoji.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReactionUsersPage {
    pub users: Vec<User>,
    /// Who the next page continues after, unless this is the last.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<UserRef>,
}

/// Changed reactions to messages of a text channel, which are sent together if
/// they change in quick succession.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReactionsUpdate {
    pub text_channel_ref: TextChannelRef,
    pub messages: Vec<MessageReactionsUpdate>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageReactionsUpdate {
    pub message_id: MessageId,
    #[serde(flatten)]
    pub reactions: MessageReactions,
    /// What led to these reactions, with only the latest change of each user
    /// and emoji.
    pub changes: Vec<ReactionChange>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReactionChange {
    pub user_ref: UserRef,
    pub emoji: String,
    /// Whether the user now reacts with the emoji, or no longer does.
    pub reacted: bool,
}
