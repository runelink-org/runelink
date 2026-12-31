//! Voice calls, which run in voice channels and are never stored.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt, time::Duration};
use uuid::Uuid;

use crate::{channel::VoiceChannelRef, user::UserRef};

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallId(Uuid);

/// One user's place in a call from one device. It outlives the media
/// connections it uses, so it stays the same when they reconnect.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallParticipantId(Uuid);

/// The SFU process that forwards a call's media. It is new each time the
/// process starts.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, Serialize, Deserialize)]
pub struct SfuId(Uuid);

macro_rules! impl_id {
    ($($id:ident),*) => {$(
        impl $id {
            #[allow(clippy::new_without_default)]
            pub fn new() -> Self {
                Self(Uuid::new_v4())
            }
        }

        impl fmt::Display for $id {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    )*};
}
impl_id!(CallId, CallParticipantId, SfuId);

/// Names a stream within its call. Clients only compare it and send it back.
pub type CallStreamId = String;

/// Media that a participant sends.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CallStream {
    pub id: CallStreamId,
    pub kind: CallStreamKind,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CallStreamKind {
    Audio,
}

/// Who is in a voice channel's call. It is always sent whole, so a newer one
/// replaces an older one, and a missed one is corrected by the next.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ChannelCall {
    pub voice_channel_ref: VoiceChannelRef,
    /// Higher in newer ones, even after the host restarted, because replies
    /// and updates can overtake each other on their way to a client.
    pub revision: u64,
    pub call: Option<Call>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Call {
    pub id: CallId,
    /// Changes when the SFU is replaced, which ends every media connection, so
    /// participants connect again without waiting for theirs to time out.
    pub sfu_id: SfuId,
    /// In the order they joined
    pub participants: Vec<CallParticipant>,
}

/// Someone in a call, once the SFU has a media connection with them, or while
/// it is expected to have one again soon.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CallParticipant {
    pub id: CallParticipantId,
    pub user_ref: UserRef,
    /// As their client says
    pub is_muted: bool,
    pub streams: Vec<CallStream>,
}

/// The calls on a host in the servers that a user is in.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct HostCalls {
    /// Whether the host has calls at all, and so voice channels can be created
    /// on it
    pub is_available: bool,
    /// Of channels that aren't listed, which have no call. Every newer update
    /// about any call on the host has a higher one.
    pub revision: u64,
    pub calls: Vec<ChannelCall>,
}

/// What a client asks about a voice channel's call. The channel's host answers,
/// and the user's home host only passes it on.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CallRequest {
    /// Asks for a place in the call and a join token, which has to be used
    /// within [`JOIN_TOKEN_LIFETIME`]. A participant who lost their media
    /// connection names their place to keep it, and gets a new one if it is
    /// gone.
    Join {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participant_id: Option<CallParticipantId>,
        is_muted: bool,
    },
    Negotiate(CallNegotiation),
    /// Tells others whether the participant is muted. Their client is what
    /// mutes them.
    SetMuted {
        participant_id: CallParticipantId,
        is_muted: bool,
    },
    Leave {
        participant_id: CallParticipantId,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CallReply {
    Joined {
        call: ChannelCall,
        participant_id: CallParticipantId,
        join_token: CallSecret,
        /// The SFU that the token is for. If the call then moves to another,
        /// the client has to join again.
        sfu_id: SfuId,
    },
    Negotiated {
        /// The answer as SDP
        answer: CallSecret,
    },
    MutedSet,
    Left,
}

/// How long a client has to use a join token.
pub const JOIN_TOKEN_LIFETIME: Duration = Duration::from_secs(30);

/// A client's offer for its media connection, which the SFU answers. Clients
/// make every offer, so two can never cross.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct CallNegotiation {
    pub participant_id: CallParticipantId,
    /// Opens a new media connection, which replaces the participant's last.
    /// Later offers for it have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_token: Option<CallSecret>,
    /// The offer as SDP
    pub offer: CallSecret,
    /// The stream to receive in each receiving media section, by MID
    pub receive: BTreeMap<String, CallStreamId>,
}

/// A join token, or SDP, which has the password of a media connection. Hosts
/// log requests and replies, which must not show them.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct CallSecret(pub String);

impl fmt::Debug for CallSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("[REDACTED]")
    }
}
