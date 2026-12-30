//! Prototype of call signaling. Clients send every request to their home
//! host, which passes it on to the host that owns the channel without
//! needing to understand it.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use uuid::Uuid;

use crate::{channel::TextChannelRef, user::UserRef};

pub type CallId = Uuid;
/// One user's place in a call from one device, which outlives the media
/// connections it uses.
pub type CallParticipantId = Uuid;
/// `<participant>:<media section>`
pub type CallStreamId = String;

/// Who is in a channel's call. It is always sent whole, so a newer one
/// replaces an older one and a missed one is corrected by the next.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ChannelCall {
    pub text_channel_ref: TextChannelRef,
    /// Higher in newer ones, even after the host restarted, because replies
    /// and updates can overtake each other on their way to a client.
    pub revision: u64,
    pub call: Option<Call>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Call {
    pub id: CallId,
    /// Changes when the SFU is replaced, which ends every media connection, so
    /// participants connect again without waiting for theirs to time out.
    pub sfu_id: Uuid,
    pub participants: Vec<CallParticipant>,
}

/// Listed only while the SFU has a media connection with them.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CallParticipant {
    pub id: CallParticipantId,
    pub user_ref: UserRef,
    pub streams: Vec<CallStream>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CallStream {
    pub id: CallStreamId,
    pub kind: CallStreamKind,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CallStreamKind {
    Audio,
    Video,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CallRequest {
    Get,
    /// Checks access and gives out a join token. A participant who lost their
    /// media connection names the place they had, to keep it.
    Join {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        participant_id: Option<CallParticipantId>,
    },
    /// The client's offer, which the SFU answers. Clients make every offer, so
    /// two can never cross. The first one of a media connection carries the
    /// join token.
    Negotiate {
        participant_id: CallParticipantId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        join_token: Option<String>,
        offer: String,
        /// The stream to receive in each receiving media section, by MID
        receive: BTreeMap<String, CallStreamId>,
    },
    Leave {
        participant_id: CallParticipantId,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CallReply {
    Call(ChannelCall),
    Joined {
        call: ChannelCall,
        participant_id: CallParticipantId,
        join_token: String,
    },
    Answer {
        answer: String,
    },
    Left,
}

/// What a join token says, signed with the owning host's key.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CallJoinClaims {
    pub iss: String,
    /// The SFU that may accept it. An SFU that restarts has a new ID, so it
    /// needn't remember the tokens used before.
    pub aud: String,
    /// The user, as `name@host`
    pub sub: String,
    pub call_id: CallId,
    pub participant_id: CallParticipantId,
    /// Accepted once
    pub jti: Uuid,
    pub iat: i64,
    pub exp: i64,
}

/// Messages from a host to an SFU over the internal API.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HostToSfu {
    /// The host's key for join tokens, as base64url
    Welcome { public_key: String },
    Negotiate {
        request: u64,
        participant_id: CallParticipantId,
        join_token: Option<String>,
        offer: String,
        receive: BTreeMap<String, CallStreamId>,
    },
    /// The participant left, or lost access.
    Remove { participant_id: CallParticipantId },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SfuToHost {
    /// Sent first, since the SFU connects to its host.
    Hello {
        sfu_id: Uuid,
    },
    Negotiated {
        request: u64,
        result: Result<String, String>,
    },
    /// A participant's media connection is up, or their streams changed.
    Connected {
        participant_id: CallParticipantId,
        streams: Vec<CallStream>,
    },
    Disconnected {
        participant_id: CallParticipantId,
    },
}
