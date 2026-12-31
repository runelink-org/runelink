//! Voice calls, which run in voice channels and are never stored.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt, time::Duration};
use uuid::Uuid;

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
