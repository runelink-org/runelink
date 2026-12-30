use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::{channel::TextChannelOwner, host::Host};

pub use crate::ids::{ProfileId, ProfileRef};

/// How a server or group DM channel shows someone, in place of the profile of
/// a user's account. It is either a server profile, which a member has in one
/// server, or a message profile, which messages link to.
///
/// - A server profile only replaces the fields it has. Its member's account
///   fills in the others.
/// - A message profile replaces every field, so that nothing of its sender's
///   other profiles shows, and always has a display name.
///
/// Neither changes who someone is, so clients show the username where they show
/// a profile on its own.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Profile {
    pub id: ProfileId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// A profile with what is only shown where it is looked at on its own.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FullProfile {
    #[serde(flatten)]
    pub profile: Profile,
    /// Plain text that can have several lines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bio: Option<String>,
}

/// A new message profile. Those that no message links to are deleted, from an
/// hour after their last change.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NewProfile {
    pub display_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bio: Option<String>,
}

/// Changes to a profile. Omitted fields are unchanged, and an explicit null
/// clears one, except for a message profile's display name.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProfileUpdate {
    #[serde(
        default,
        deserialize_with = "crate::edit::nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub display_name: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "crate::edit::nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub bio: Option<Option<String>>,
}

/// A message profile with the server or DM channel whose messages use it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct OwnedProfile {
    pub host: Host,
    #[serde(flatten)]
    pub owner: TextChannelOwner,
    pub profile: Profile,
}
