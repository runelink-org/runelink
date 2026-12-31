//! The internal API between a host and its SFU: JSON messages on a WebSocket
//! that the SFU opens. Both are the same version of this program, so it can
//! change freely.

use std::net::SocketAddr;

use runelink_types::call::{
    CallId, CallNegotiation, CallParticipantId, CallSecret, CallStream, SfuId,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// What a join token says, as a JWT signed with the host's key. It lets one
/// participant open one media connection.
#[derive(Serialize, Deserialize)]
pub struct JoinClaims {
    pub iss: String,
    /// The SFU that may accept it. An SFU that restarted has a new ID, so it
    /// needn't know the tokens used before.
    pub aud: SfuId,
    /// The user, as `name@host`
    pub sub: String,
    pub call_id: CallId,
    pub participant_id: CallParticipantId,
    /// Accepted once
    pub jti: Uuid,
    pub iat: i64,
    pub exp: i64,
}

/// What a local SFU is started with, in one line on its stdin, since other
/// users of the machine can see arguments.
#[derive(Serialize, Deserialize)]
pub struct SfuConfig {
    /// The host's WebSocket for SFUs
    pub url: String,
    /// What to authenticate to the host with
    pub secret: String,
    /// Where to receive media, over both UDP and TCP
    pub bind_addr: SocketAddr,
    /// Where clients reach `bind_addr`
    pub public_addr: SocketAddr,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HostToSfu {
    /// The host's Ed25519 key for join tokens, as base64url
    Welcome { public_key: String },
    Negotiate {
        request: u64,
        negotiation: CallNegotiation,
    },
    /// The participant left, or lost access.
    Remove { participant_id: CallParticipantId },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SfuToHost {
    /// Sent first
    Hello {
        sfu_id: SfuId,
    },
    /// The answer, or why there is none
    Negotiated {
        request: u64,
        result: Result<CallSecret, String>,
    },
    Media(MediaEvent),
}

/// What happened to a participant's media connection
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaEvent {
    /// It is up, or the streams they send changed.
    Connected {
        participant_id: CallParticipantId,
        streams: Vec<CallStream>,
        /// Whether it just came up
        is_new: bool,
    },
    /// It ended without the host removing them.
    Disconnected(CallParticipantId),
}
