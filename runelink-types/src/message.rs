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
    /// The message replied to as it is now, present whenever `reply_to` names
    /// a message in the same text channel, as replies are sent to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_preview: Option<MessageReplyPreview>,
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

/// What a reply shows of the message it replies to. The host fills it in
/// whenever it reads the reply, so it follows edits and deletions.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageReplyPreview {
    pub author: Option<User>,
    #[serde(flatten)]
    pub content: MessageContent,
}

/// Which page of a text channel's messages to get. On the wire, the cursor is
/// one of the `before`, `after`, or `around` fields, and unknown fields are
/// rejected, so that a host never ignores a cursor it doesn't know.
#[derive(Clone, Copy, Debug, Default, Serialize, PartialEq, Eq)]
#[serde(into = "MessagePageQueryWire")]
pub struct MessagePageQuery {
    /// Without a cursor, the page ends at the newest message.
    pub cursor: Option<MessagePageCursor>,
    /// At most this many messages, which must be at least 1. Without it, the
    /// channel's host picks a default, and it lowers limits above its
    /// maximum.
    pub limit: Option<u32>,
}

/// Where a page of messages is, by a message in the same text channel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessagePageCursor {
    /// The messages just before this one.
    Before(MessageId),
    /// The messages just after this one.
    After(MessageId),
    /// This message, with up to `(limit - 1) / 2` messages before it and the
    /// rest of the limit after it.
    Around(MessageId),
}

impl MessagePageCursor {
    /// The name of the cursor's wire field.
    pub fn name(self) -> &'static str {
        match self {
            Self::Before(_) => "before",
            Self::After(_) => "after",
            Self::Around(_) => "around",
        }
    }

    pub fn message_id(self) -> MessageId {
        match self {
            Self::Before(id) | Self::After(id) | Self::Around(id) => id,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MessagePageQueryWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    around: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
}

impl From<MessagePageQuery> for MessagePageQueryWire {
    fn from(query: MessagePageQuery) -> Self {
        let mut wire = Self {
            before: None,
            after: None,
            around: None,
            limit: query.limit,
        };
        match query.cursor {
            None => {}
            Some(MessagePageCursor::Before(id)) => wire.before = Some(id),
            Some(MessagePageCursor::After(id)) => wire.after = Some(id),
            Some(MessagePageCursor::Around(id)) => wire.around = Some(id),
        }
        wire
    }
}

impl TryFrom<MessagePageQueryWire> for MessagePageQuery {
    type Error = &'static str;

    fn try_from(wire: MessagePageQueryWire) -> Result<Self, Self::Error> {
        let cursor = match (wire.before, wire.after, wire.around) {
            (None, None, None) => None,
            (Some(id), None, None) => Some(MessagePageCursor::Before(id)),
            (None, Some(id), None) => Some(MessagePageCursor::After(id)),
            (None, None, Some(id)) => Some(MessagePageCursor::Around(id)),
            _ => {
                return Err(
                    "at most one of `before`, `after`, and `around` may be set",
                );
            }
        };
        Ok(Self {
            cursor,
            limit: wire.limit,
        })
    }
}

/// Parses the wire fields as a map, which a `#[serde(flatten)]`ed query gets
/// with every field its container doesn't take, unknown ones included. A
/// derived struct would only see the fields it knows there.
impl<'de> Deserialize<'de> for MessagePageQuery {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct Visitor;

        impl<'de> serde::de::Visitor<'de> for Visitor {
            type Value = MessagePageQuery;

            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a message page query")
            }

            fn visit_map<A>(self, map: A) -> Result<Self::Value, A::Error>
            where
                A: serde::de::MapAccess<'de>,
            {
                MessagePageQueryWire::deserialize(
                    serde::de::value::MapAccessDeserializer::new(map),
                )?
                .try_into()
                .map_err(serde::de::Error::custom)
            }
        }

        deserializer.deserialize_map(Visitor)
    }
}

/// A page of a text channel's messages.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessagePage {
    /// Newest first.
    pub messages: Vec<Message>,
    /// Whether the channel has messages older than the oldest on this page.
    /// An empty page after a cursor message has more before, the cursor.
    pub has_more_before: bool,
    /// Whether the channel has messages newer than the newest on this page.
    /// An empty page before a cursor message has more after, the cursor.
    pub has_more_after: bool,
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
    fn reply_previews_are_flat_and_show_deletions() {
        for (body, deleted_at) in [
            (json!("Does 5 PM work?\nOr later?"), Value::Null),
            (Value::Null, json!("2026-10-19T12:00:01Z")),
        ] {
            let mut wire = wire_message(json!("Sure"), Value::Null);
            wire["reply_preview"] = json!({
                "author": null,
                "body": body,
                "deleted_at": deleted_at,
            });
            let message: Message =
                serde_json::from_value(wire.clone()).unwrap();
            assert!(message.reply_preview.is_some());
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
