use serde::{Deserialize, Serialize};
use std::fmt;
use time::{OffsetDateTime, UtcOffset};

use crate::{
    asset::Asset,
    host::Host,
    ids::{AssetId, ServerThreadId, TextChannelId, TextChannelRef},
    metadata::Metadata,
    profile::{Profile, ProfileId},
    reaction::MessageReactions,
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
    /// The message profile that is shown in place of the author's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<Profile>,
    /// A message in the same text channel.
    pub reply_to: Option<MessageId>,
    /// The message replied to as it is now, present whenever `reply_to` names
    /// a message in the same text channel, as replies are sent to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_preview: Option<MessageReplyPreview>,
    /// The thread started from this message, if any. Starting or deleting the
    /// thread doesn't send the message again, since `ThreadUpserted` and
    /// `ThreadDeleted` say so.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ServerThreadId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    /// In the order that the author chose. They are on the message's host, and
    /// any that were deleted are left out.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<Asset>,
    /// Only in replies to requests for messages, and left out if no one ever
    /// reacted. Creating, editing, or deleting a message doesn't send them,
    /// since they change with `ReactionsUpdated`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reactions: Option<MessageReactions>,
    #[serde(flatten)]
    pub content: MessageContent,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// The time that is shown in place of `created_at`, which messages stay
    /// ordered by.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub displayed_created_at: Option<OffsetDateTime>,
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
    /// Completed uploads to the asset store of the message's channel, in
    /// order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AssetId>,
    /// A retry with the same key fails with the original message's ref
    /// instead of creating the message again, without comparing their
    /// contents. Never returned in messages.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idempotency_key: Option<MessageIdempotencyKey>,
    /// A message profile of the server or DM channel to show in place of the
    /// author's own. Only its admins can set this or `displayed_created_at`,
    /// and neither can be changed afterwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<ProfileId>,
    /// A time to show in place of when the message is sent, such as that of
    /// what it was copied from.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub displayed_created_at: Option<OffsetDateTime>,
}

/// What a reply shows of the message it replies to. The host fills it in
/// whenever it reads the reply, so it follows edits and deletions.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageReplyPreview {
    pub author: Option<User>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<Profile>,
    #[serde(flatten)]
    pub content: MessageContent,
}

/// Which page of a text channel's messages to get. On the wire, the cursor is
/// one of the `before`, `after`, `around`, `before_time`, `after_time`, or
/// `around_time` fields, and unknown fields are rejected, so that a host never
/// ignores a cursor it doesn't know.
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

/// Where a page of messages is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessagePageCursor {
    /// The messages just before this position.
    Before(MessagePagePosition),
    /// The messages just after this position.
    After(MessagePagePosition),
    /// The messages around this position: a message with up to
    /// `(limit - 1) / 2` messages before it and the rest of the limit after
    /// it, or up to `limit / 2` messages before a time and the rest from it.
    Around(MessagePagePosition),
}

/// A position in a text channel's messages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MessagePagePosition {
    /// A message in the same text channel, which pages before or after it
    /// leave out.
    Message(MessageId),
    /// A time, which messages created at it are after. Hosts truncate it to
    /// microseconds.
    Time(OffsetDateTime),
}

impl MessagePageCursor {
    pub fn position(self) -> MessagePagePosition {
        match self {
            Self::Before(position)
            | Self::After(position)
            | Self::Around(position) => position,
        }
    }

    /// The name of the cursor's wire field.
    pub fn name(self) -> &'static str {
        use MessagePagePosition::*;
        match self {
            Self::Before(Message(_)) => "before",
            Self::After(Message(_)) => "after",
            Self::Around(Message(_)) => "around",
            Self::Before(Time(_)) => "before_time",
            Self::After(Time(_)) => "after_time",
            Self::Around(Time(_)) => "around_time",
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MessagePageQueryWire {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    before: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    after: Option<MessageId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    around: Option<MessageId>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    before_time: Option<OffsetDateTime>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    after_time: Option<OffsetDateTime>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        with = "time::serde::rfc3339::option"
    )]
    around_time: Option<OffsetDateTime>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    limit: Option<u32>,
}

impl From<MessagePageQuery> for MessagePageQueryWire {
    fn from(query: MessagePageQuery) -> Self {
        use MessagePagePosition::*;
        let mut wire = Self {
            limit: query.limit,
            ..Self::default()
        };
        match query.cursor {
            None => {}
            Some(MessagePageCursor::Before(Message(id))) => {
                wire.before = Some(id)
            }
            Some(MessagePageCursor::After(Message(id))) => {
                wire.after = Some(id)
            }
            Some(MessagePageCursor::Around(Message(id))) => {
                wire.around = Some(id)
            }
            Some(MessagePageCursor::Before(Time(time))) => {
                wire.before_time = Some(time)
            }
            Some(MessagePageCursor::After(Time(time))) => {
                wire.after_time = Some(time)
            }
            Some(MessagePageCursor::Around(Time(time))) => {
                wire.around_time = Some(time)
            }
        }
        wire
    }
}

impl TryFrom<MessagePageQueryWire> for MessagePageQuery {
    type Error = &'static str;

    fn try_from(wire: MessagePageQueryWire) -> Result<Self, Self::Error> {
        use MessagePagePosition::*;
        let cursors = [
            wire.before.map(|id| MessagePageCursor::Before(Message(id))),
            wire.after.map(|id| MessagePageCursor::After(Message(id))),
            wire.around.map(|id| MessagePageCursor::Around(Message(id))),
            wire.before_time
                .map(|time| MessagePageCursor::Before(Time(time))),
            wire.after_time
                .map(|time| MessagePageCursor::After(Time(time))),
            wire.around_time
                .map(|time| MessagePageCursor::Around(Time(time))),
        ];
        let mut cursors = cursors.into_iter().flatten();
        let cursor = cursors.next();
        if cursors.next().is_some() {
            return Err("at most one of `before`, `after`, `around`, \
                `before_time`, `after_time`, and `around_time` may be set");
        }
        // The database stores times in UTC, which may be past an offset
        // time's year
        if let Some(cursor) = cursor
            && let Time(time) = cursor.position()
            && time.checked_to_offset(UtcOffset::UTC).is_none()
        {
            return Err(
                "cursor times must be within years -9999 to 9999 in UTC",
            );
        }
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
    /// Omitted preserves the attachments, and a list replaces them, in order.
    /// It may have both the message's own and new ones, as in
    /// [`NewMessage::attachments`]. Files that were uploaded with the message
    /// are deleted if it leaves them out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attachments: Option<Vec<AssetId>>,
    #[serde(with = "time::serde::rfc3339")]
    pub expected_updated_at: OffsetDateTime,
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
