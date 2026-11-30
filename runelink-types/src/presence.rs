use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::{
    channel::{TextChannelId, TextChannelOwner, TextChannelRef},
    user::UserRef,
};

/// How often a client sends the text channels its user is typing in while
/// there are any, even if they haven't changed.
pub const TYPING_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);
/// How long a host keeps a connection's typing channels after the last time
/// the connection sent them.
pub const TYPING_TIMEOUT: Duration = Duration::from_secs(10);
/// The most text channels a user can be typing in at once.
pub const MAX_TYPING_CHANNELS: usize = 10;

/// A user's presence status, as other users see it.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum PresenceStatus {
    Online,
    DoNotDisturb,
    Offline,
}

/// The presence status a user chose for themselves while they are online.
/// Users are online again whenever they come back after being offline.
#[derive(
    Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash,
)]
#[serde(rename_all = "snake_case")]
pub enum ChosenPresenceStatus {
    #[default]
    Online,
    DoNotDisturb,
    /// Shown to other users as offline.
    Invisible,
}

impl ChosenPresenceStatus {
    /// The status other users see while the user is online.
    pub fn shown(self) -> PresenceStatus {
        match self {
            Self::Online => PresenceStatus::Online,
            Self::DoNotDisturb => PresenceStatus::DoNotDisturb,
            Self::Invisible => PresenceStatus::Offline,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserPresenceStatus {
    pub user_ref: UserRef,
    pub status: PresenceStatus,
}

/// A user's presence status, sent by a server's or DM channel's host to the
/// users on the receiving host who share one of its servers or DM channels
/// with them.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct RelayedPresenceStatus {
    pub user_ref: UserRef,
    pub status: PresenceStatus,
    pub recipients: Vec<UserRef>,
}

/// The users typing in a text channel, sent by its host to the members of
/// its server or DM channel. A newer list replaces an older one.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelTyping {
    pub text_channel_ref: TextChannelRef,
    pub user_refs: Vec<UserRef>,
}

/// The text channels on the receiving host that a user is typing in, sent by
/// their home host. A newer list replaces an older one.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserTyping {
    pub user_ref: UserRef,
    pub text_channel_ids: Vec<TextChannelId>,
}

/// The users typing in a text channel on the sending host, with what owns
/// the text channel there, for its members on the receiving host. On the
/// wire the owner is flattened into exactly one of `server_id` or
/// `dm_channel_id`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnedChannelTyping {
    #[serde(flatten)]
    pub owner: TextChannelOwner,
    pub typing: ChannelTyping,
}

/// What a host knows about typing that a peer should: the text channels on
/// the peer that the host's users are typing in, and who is typing in the
/// text channels of the host's servers and DM channels that the peer's users
/// are in.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct TypingSnapshot {
    pub users: Vec<UserTyping>,
    pub channels: Vec<OwnedChannelTyping>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn statuses_have_stable_wire_names() {
        assert_eq!(
            serde_json::to_value([
                PresenceStatus::Online,
                PresenceStatus::DoNotDisturb,
                PresenceStatus::Offline,
            ])
            .unwrap(),
            serde_json::json!(["online", "do_not_disturb", "offline"])
        );
        assert_eq!(
            serde_json::to_value(ChosenPresenceStatus::Invisible).unwrap(),
            "invisible"
        );
    }

    #[test]
    fn invisible_users_are_shown_offline() {
        assert_eq!(
            ChosenPresenceStatus::Invisible.shown(),
            PresenceStatus::Offline
        );
    }
}
