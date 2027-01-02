use serde::{Deserialize, Serialize};
use std::fmt;
use time::OffsetDateTime;

use crate::{
    channel::ServerChannel,
    host::Host,
    profile::Profile,
    thread::ServerThread,
    user::{User, UserRef},
};

pub use crate::ids::{ServerId, ServerRef};

/// Who can join a server and look it up.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "sqlx", derive(sqlx::Type))]
#[cfg_attr(
    feature = "sqlx",
    sqlx(type_name = "server_visibility", rename_all = "lowercase")
)]
pub enum ServerVisibility {
    /// Anyone can look it up and join.
    Public,
    /// Only members can look it up, and joining takes an invite.
    Private,
}

impl ServerVisibility {
    /// Whether a server is discoverable unless its admins say otherwise.
    pub fn default_discoverable(self) -> bool {
        self == Self::Public
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "sqlx", derive(sqlx::FromRow))]
pub struct Server {
    pub id: ServerId,
    pub host: Host,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub visibility: ServerVisibility,
    /// Whether its host lists it to non-members, who only see a
    /// [`ServerPreview`].
    pub discoverable: bool,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// What people who aren't in a server see of it, when it is public or
/// discoverable or they have an invite.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerPreview {
    pub id: ServerId,
    pub host: Host,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub visibility: ServerVisibility,
    /// Whether it is private and the user who asked, who isn't in it, has an
    /// invite to it: the one whose code they gave, or without a code, one for
    /// them.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub invited: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewServer {
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub visibility: ServerVisibility,
    /// Defaults to [`ServerVisibility::default_discoverable`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discoverable: Option<bool>,
    /// Also create the default channels: a "general" text channel.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default_channels: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerWithChannels {
    pub server: Server,
    pub channels: Vec<ServerChannel>,
}

/// What clients show of a server that a user is in before they open it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct JoinedServer {
    pub server: Server,
    pub channels: Vec<ServerChannel>,
    /// Those that aren't archived, except for forum posts.
    pub threads: Vec<ServerThread>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "sqlx", derive(sqlx::Type))]
#[cfg_attr(
    feature = "sqlx",
    sqlx(type_name = "server_role", rename_all = "lowercase")
)]
pub enum ServerRole {
    Member,
    Admin,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerMembership {
    pub server: Server,
    pub user_ref: UserRef,
    pub role: ServerRole,
    #[serde(with = "time::serde::rfc3339")]
    pub joined_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub synced_at: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FullServerMembership {
    pub server: Server,
    pub user: User,
    /// Their server profile, if they have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<Profile>,
    pub role: ServerRole,
    #[serde(with = "time::serde::rfc3339")]
    pub joined_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub synced_at: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerMember {
    pub user: User,
    /// Their server profile, if they have one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<Profile>,
    pub role: ServerRole,
    #[serde(with = "time::serde::rfc3339")]
    pub joined_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewServerMembership {
    pub user_ref: UserRef,
    pub server_ref: ServerRef,
    /// Needed to join a private server, unless an invite is for the user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_code: Option<String>,
}

/// Changes to a server member.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ServerMembershipUpdate {
    pub role: ServerRole,
}

/// Moves a server to an index among the servers a user is in, which only
/// changes the order they see. Indices past the end place it last.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ServerMove {
    pub index: u32,
}

/// A new membership sent to the server's own host, with the user's profile.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewServerMembershipFull {
    pub user: User,
    pub server_id: ServerId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite_code: Option<String>,
}

impl ServerPreview {
    pub fn to_ref(&self) -> ServerRef {
        ServerRef::new(self.host.clone(), self.id)
    }
}

impl From<Server> for ServerPreview {
    fn from(server: Server) -> Self {
        ServerPreview {
            id: server.id,
            host: server.host,
            title: server.title,
            description: server.description,
            visibility: server.visibility,
            invited: false,
        }
    }
}

impl Server {
    pub fn to_ref(&self) -> ServerRef {
        ServerRef::new(self.host.clone(), self.id)
    }

    /// Whether anyone may know that it exists. Other servers can't be told
    /// from missing ones without being in them or invited to them.
    pub fn is_listed(&self) -> bool {
        self.visibility == ServerVisibility::Public || self.discoverable
    }

    pub fn verbose(&self) -> String {
        format!("{} ({})", self.title, self.id)
    }
}

impl fmt::Display for Server {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.title)
    }
}

impl From<FullServerMembership> for ServerMembership {
    fn from(full_membership: FullServerMembership) -> Self {
        ServerMembership {
            server: full_membership.server,
            user_ref: full_membership.user.as_ref(),
            role: full_membership.role,
            joined_at: full_membership.joined_at,
            updated_at: full_membership.updated_at,
            synced_at: full_membership.synced_at,
        }
    }
}

impl From<FullServerMembership> for ServerMember {
    fn from(full_membership: FullServerMembership) -> Self {
        ServerMember {
            user: full_membership.user,
            profile: full_membership.profile,
            role: full_membership.role,
            joined_at: full_membership.joined_at,
            updated_at: full_membership.updated_at,
        }
    }
}

impl ServerMembership {
    pub fn as_full(
        self,
        user: User,
        profile: Option<Profile>,
    ) -> FullServerMembership {
        FullServerMembership {
            server: self.server,
            user,
            profile,
            role: self.role,
            joined_at: self.joined_at,
            updated_at: self.updated_at,
            synced_at: self.synced_at,
        }
    }
}

impl NewServerMembership {
    pub fn as_full(self, user: User) -> NewServerMembershipFull {
        NewServerMembershipFull {
            user,
            server_id: self.server_ref.id,
            invite_code: self.invite_code,
        }
    }
}

impl NewServerMembershipFull {
    /// The membership on `host`, the host that received it, which is the
    /// server's host.
    pub fn with_host(self, host: Host) -> NewServerMembership {
        NewServerMembership {
            user_ref: self.user.as_ref(),
            server_ref: ServerRef::new(host, self.server_id),
            invite_code: self.invite_code,
        }
    }
}

/// Changes to a server. Omitted fields are unchanged; an explicit null
/// description clears it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ServerUpdate {
    #[serde(with = "time::serde::rfc3339")]
    pub expected_updated_at: OffsetDateTime,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(
        default,
        deserialize_with = "crate::edit::nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub description: Option<Option<String>>,
    /// Changing it also resets `discoverable` to the new visibility's default,
    /// unless that is given too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Option<ServerVisibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discoverable: Option<bool>,
}
