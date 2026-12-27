use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::{
    channel::{ServerChannelId, TextChannelOwner, TextChannelRef},
    message::MessageId,
    thread::ServerThreadId,
};

/// Unread counts stop at this many messages.
pub const UNREAD_COUNT_LIMIT: u32 = 100;

/// A message's place in its text channel, whose messages are ordered by
/// creation time, then ID.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessagePosition {
    pub id: MessageId,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}

/// What a user has read in a text channel: every message up to the latest one
/// they have read, and the messages after it that they read on their own.
/// Only the user sees their read positions, which their home host keeps and
/// only moves forward. The host of a text channel on another host is given
/// them only to count the unread messages there and to list threads by whether
/// they joined or have read them.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReadPosition {
    pub text_channel_ref: TextChannelRef,
    /// The latest message up to which they have read every message, if they
    /// have read through any, which they haven't in a thread they joined
    /// before it had messages. Marks are kept either way.
    pub message: Option<MessagePosition>,
    /// The messages after `message` that they read on their own, oldest
    /// first. Moving `message` past them drops them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub marks: Vec<MessagePosition>,
}

impl ReadPosition {
    /// A position without marks.
    pub fn new(
        text_channel_ref: TextChannelRef,
        message: Option<MessagePosition>,
    ) -> Self {
        Self {
            text_channel_ref,
            message,
            marks: Vec::new(),
        }
    }
}

/// A user's read position in a text channel, with how far the channel has
/// gone past it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReadPositionSummary {
    pub text_channel_ref: TextChannelRef,
    /// The server channel that owns the text channel, or the thread's parent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<ServerChannelId>,
    /// The thread that owns the text channel, if one does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ServerThreadId>,
    /// The latest message up to which the user has read every message, if
    /// they have read through any.
    pub read_message: Option<MessagePosition>,
    /// The messages after `read_message` that the user read on their own,
    /// oldest first.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub read_marks: Vec<MessagePosition>,
    /// The channel's latest message, unless it has none.
    pub latest_message: Option<MessagePosition>,
    /// The unread messages after `read_message`, leaving out those in
    /// `read_marks`, deleted messages, and the user's own, up to
    /// [`UNREAD_COUNT_LIMIT`]. An archived thread counts none, and a forum
    /// leaves out its closed posts.
    pub unread_count: u32,
}

/// A read position in a text channel on the sending host, with what owns the
/// text channel there, which the reader's home host keeps so that it can drop
/// the position once they leave or the channel is deleted. On the wire the
/// owner is flattened into exactly one of `server_id` or `dm_channel_id`.
///
/// A read position in a thread's text channel is also the reader's membership
/// of the thread, so it only starts when they join the thread. Positions from
/// another host are always at a message, without marks.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnedReadPosition {
    #[serde(flatten)]
    pub owner: TextChannelOwner,
    /// The server channel that owns the text channel, or the thread's parent,
    /// which only servers have.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<ServerChannelId>,
    /// The thread that owns the text channel, if one does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<ServerThreadId>,
    pub read_position: ReadPosition,
}

impl OwnedReadPosition {
    /// Whether the server channel is given exactly when a server owns the
    /// text channel, which threads also need.
    pub fn is_consistent(&self) -> bool {
        let is_server = matches!(self.owner, TextChannelOwner::Server(_));
        is_server == self.channel_id.is_some()
            && (is_server || self.thread_id.is_none())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::{
        channel::TextChannelId, dm_channel::DmChannelId, host::Host,
        server::ServerId,
    };

    #[test]
    fn marks_are_listed_after_a_floor_that_may_be_null() {
        let text_channel_ref = TextChannelRef::new(
            Host::parse("example.com").unwrap(),
            TextChannelId::new(),
        );
        let mark = MessagePosition {
            id: MessageId::new(),
            created_at: OffsetDateTime::UNIX_EPOCH,
        };
        let wire_ref = json!({
            "host": "example.com",
            "id": text_channel_ref.id.as_uuid().to_string(),
        });
        let wire_mark = json!({
            "id": mark.id.as_uuid().to_string(),
            "created_at": "1970-01-01T00:00:00Z",
        });
        let position = ReadPosition {
            text_channel_ref: text_channel_ref.clone(),
            message: None,
            marks: vec![mark],
        };
        let wire = json!({
            "text_channel_ref": wire_ref,
            "message": null,
            "marks": [wire_mark],
        });
        assert_eq!(serde_json::to_value(&position).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<ReadPosition>(wire).unwrap(),
            position
        );
        let summary = ReadPositionSummary {
            text_channel_ref,
            channel_id: None,
            thread_id: None,
            read_message: None,
            read_marks: vec![mark],
            latest_message: Some(mark),
            unread_count: 0,
        };
        let wire = json!({
            "text_channel_ref": wire_ref,
            "read_message": null,
            "read_marks": [wire_mark],
            "latest_message": wire_mark,
            "unread_count": 0,
        });
        assert_eq!(serde_json::to_value(&summary).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<ReadPositionSummary>(wire).unwrap(),
            summary
        );
    }

    #[test]
    fn owned_read_positions_flatten_their_owner() {
        let read_position = ReadPosition::new(
            TextChannelRef::new(
                Host::parse("example.com").unwrap(),
                TextChannelId::new(),
            ),
            Some(MessagePosition {
                id: MessageId::new(),
                created_at: OffsetDateTime::UNIX_EPOCH,
            }),
        );
        let server_id = ServerId::new();
        let channel_id = ServerChannelId::new();
        let dm_channel_id = DmChannelId::new();
        for (owned, expected) in [
            (
                OwnedReadPosition {
                    owner: TextChannelOwner::Server(server_id),
                    channel_id: Some(channel_id),
                    thread_id: None,
                    read_position: read_position.clone(),
                },
                json!({
                    "server_id": server_id,
                    "channel_id": channel_id,
                    "read_position": read_position,
                }),
            ),
            (
                OwnedReadPosition {
                    owner: TextChannelOwner::DmChannel(dm_channel_id),
                    channel_id: None,
                    thread_id: None,
                    read_position: read_position.clone(),
                },
                json!({
                    "dm_channel_id": dm_channel_id,
                    "read_position": read_position,
                }),
            ),
        ] {
            assert!(owned.is_consistent());
            assert_eq!(serde_json::to_value(&owned).unwrap(), expected);
            assert_eq!(
                serde_json::from_value::<OwnedReadPosition>(expected).unwrap(),
                owned
            );
        }
    }
}
