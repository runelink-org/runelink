use serde::{Deserialize, Serialize};
use std::fmt;
use time::OffsetDateTime;

use crate::{
    host::Host,
    ids::{TextChannelId, TextChannelRef},
    metadata::Metadata,
    user::{User, UserRef},
};

pub use crate::ids::{MessageId, MessageIdempotencyKey, MessageRef};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Message {
    pub id: MessageId,
    /// The host of the message's text channel.
    pub host: Host,
    pub text_channel_id: TextChannelId,
    pub author: Option<User>,
    /// A message in the same text channel.
    pub reply_to: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    #[serde(flatten)]
    pub content: MessageContent,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub edited_at: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewMessage {
    pub author: UserRef,
    pub body: String,
    #[serde(default)]
    pub reply_to: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    /// A retry with the same key fails with the original message's ref
    /// instead of creating the message again, without comparing their
    /// contents. Never returned in messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<MessageIdempotencyKey>,
}

/// Which page of a text channel's messages to get.
#[derive(
    Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq,
)]
pub struct MessagePageQuery {
    /// Only messages before this one, which must be in the same text
    /// channel. Without it, the page starts at the newest message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before: Option<MessageId>,
    /// At most this many messages, which must be at least 1. Without it, the
    /// channel's host picks a default, and it lowers limits above its
    /// maximum.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// A page of a text channel's messages.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessagePage {
    /// Newest first.
    pub messages: Vec<Message>,
    /// Whether the channel has messages before the oldest on this page.
    pub has_more: bool,
}

/// The `details` of the error that a message create gets when its author
/// already sent a message with the same idempotency key.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DuplicateMessage {
    pub message_ref: MessageRef,
}

impl DuplicateMessage {
    pub const CODE: &str = "duplicate_message";
}

/// The wire format has nullable `body` and `deleted_at` fields. Parsing validates
/// their relationship once, so consumers cannot observe an inconsistent state.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(untagged)]
pub enum MessageContent {
    Active {
        body: String,
        deleted_at: (),
    },
    Deleted {
        body: (),
        #[serde(with = "time::serde::rfc3339")]
        deleted_at: OffsetDateTime,
    },
}

impl MessageContent {
    pub fn body(&self) -> Option<&str> {
        match self {
            Self::Active { body, .. } => Some(body),
            Self::Deleted { .. } => None,
        }
    }
}

impl Message {
    pub fn to_ref(&self) -> MessageRef {
        MessageRef::new(self.host.clone(), self.id)
    }

    pub fn text_channel_ref(&self) -> TextChannelRef {
        TextChannelRef::new(self.host.clone(), self.text_channel_id)
    }
}

impl fmt::Display for Message {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(reply_to) = self.reply_to {
            write!(f, "[reply to {reply_to}] ")?;
        }
        write!(
            f,
            "{}: {}",
            self.author
                .as_ref()
                .map(|u| u.name.as_str())
                // Deleting a user clears the author of their messages
                .unwrap_or("[deleted user]"),
            self.content.body().unwrap_or("[Message deleted]")
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn wire_message(body: Value, deleted_at: Value) -> Value {
        json!({
            "id": MessageId::new(),
            "host": "localhost",
            "text_channel_id": TextChannelId::new(),
            "author": null,
            "reply_to": MessageId::new(),
            "body": body,
            "deleted_at": deleted_at,
            "created_at": "2026-10-19T12:00:00Z",
            "edited_at": null,
            "updated_at": "2026-10-19T12:00:00Z"
        })
    }

    #[test]
    fn message_content_states_round_trip() {
        for wire in [
            wire_message(json!("hello"), Value::Null),
            wire_message(Value::Null, json!("2026-10-19T12:00:01Z")),
        ] {
            let message: Message =
                serde_json::from_value(wire.clone()).unwrap();
            assert_eq!(serde_json::to_value(message).unwrap(), wire);
        }
    }

    #[test]
    fn invalid_content_states_are_rejected() {
        for wire in [
            wire_message(Value::Null, Value::Null),
            wire_message(json!("deleted text"), json!("2026-10-19T12:00:01Z")),
        ] {
            assert!(serde_json::from_value::<Message>(wire).is_err());
        }
    }
}

/// An edit never changes identity, authorship, channel, or reply target.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MessageUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body: Option<String>,
    /// Omitted preserves metadata, null clears it, and an object replaces it.
    #[serde(
        default,
        deserialize_with = "crate::edit::nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub metadata: Option<Option<Metadata>>,
    #[serde(with = "time::serde::rfc3339")]
    pub expected_updated_at: OffsetDateTime,
}
