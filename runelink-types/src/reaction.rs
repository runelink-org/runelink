use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::{
    channel::{TextChannelOwner, TextChannelRef},
    message::MessageId,
    user::UserRef,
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
    /// may arrive out of order, so clients keep the later ones. Those of
    /// deleted accounts go without changing this, so clients replace what they
    /// have with others of the same time.
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReactionCount {
    pub emoji: String,
    pub count: u32,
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

/// Changed reactions, with the owner of the text channel on its host.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnedReactionsUpdate {
    #[serde(flatten)]
    pub owner: TextChannelOwner,
    #[serde(flatten)]
    pub update: ReactionsUpdate,
}
