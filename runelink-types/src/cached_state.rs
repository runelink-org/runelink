use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::ids::{DmChannelId, ServerId};

/// The versions of what a host has cached of another host's state, other than
/// its users: the servers and DM channels there that the caching host's users
/// are in.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct CachedState {
    pub servers: Vec<CachedServer>,
    pub server_members: Vec<CachedMember<ServerId>>,
    pub dm_channels: Vec<CachedDmChannel>,
    pub dm_members: Vec<CachedMember<DmChannelId>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CachedUser {
    pub name: String,
    /// Tells the account from others that have had its name.
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CachedServer {
    pub id: ServerId,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CachedDmChannel {
    pub id: DmChannelId,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub latest_message_created_at: Option<OffsetDateTime>,
}

/// The membership of one of the caching host's users in a server or DM
/// channel.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CachedMember<OwnerId> {
    pub owner_id: OwnerId,
    pub name: String,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}
