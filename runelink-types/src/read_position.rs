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

/// The latest message a user has read in a text channel. Only the user sees
/// their read positions, which their home host keeps and only moves forward.
/// The host of a text channel on another host is given them only to count
/// the unread messages there.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReadPosition {
    pub text_channel_ref: TextChannelRef,
    pub message: MessagePosition,
}

/// A user's read position in a text channel, with how far the channel has
/// gone past it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReadPositionSummary {
    pub text_channel_ref: TextChannelRef,
    /// The latest message the user has read, unless they have read none.
    pub read_message: Option<MessagePosition>,
    /// The channel's latest message, unless it has none.
    pub latest_message: Option<MessagePosition>,
    /// The messages after the read position, leaving out deleted messages
    /// and the user's own, up to [`UNREAD_COUNT_LIMIT`].
    pub unread_count: u32,
}

/// A read position in a text channel on the sending host, with what owns the
/// text channel there, which the reader's home host keeps so that it can drop
/// the position once they leave or the channel is deleted. On the wire the
/// owner is flattened into exactly one of `server_id` or `dm_channel_id`.
///
/// A read position in a thread's text channel is also the reader's membership
/// of the thread, so it only starts when they join the thread.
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
    fn owned_read_positions_flatten_their_owner() {
        let read_position = ReadPosition {
            text_channel_ref: TextChannelRef::new(
                Host::parse("example.com").unwrap(),
                TextChannelId::new(),
            ),
            message: MessagePosition {
                id: MessageId::new(),
                created_at: OffsetDateTime::UNIX_EPOCH,
            },
        };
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
