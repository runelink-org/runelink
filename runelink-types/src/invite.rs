use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};

use crate::{edit::nullable_patch, user::UserRef};

/// How long an invite for one person lasts unless its creator says otherwise.
pub const SINGLE_USE_INVITE_LIFETIME: Duration = Duration::days(30);
/// How long an invite for several people lasts unless its creator says
/// otherwise.
pub const MULTI_USE_INVITE_LIFETIME: Duration = Duration::days(90);

/// An invite to a private server, which only its admins see. Anyone else only
/// has its code, which identifies it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerInvite {
    pub code: String,
    /// The only user who can use it, if it is for one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_ref: Option<UserRef>,
    /// Unlimited if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<u32>,
    pub creator: UserRef,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// Never if absent.
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at: Option<OffsetDateTime>,
    #[serde(
        default,
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    pub revoked_at: Option<OffsetDateTime>,
    /// Who joined with it, in order.
    pub uses: Vec<ServerInviteUse>,
}

impl ServerInvite {
    /// Whether it was revoked or has no uses left, neither of which can be
    /// undone.
    pub fn is_spent(&self) -> bool {
        self.revoked_at.is_some()
            || self
                .max_uses
                .is_some_and(|max_uses| self.uses.len() >= max_uses as usize)
    }

    /// Whether it lets a user join.
    pub fn admits(&self, user_ref: &UserRef, now: OffsetDateTime) -> bool {
        !self.is_spent()
            && !self.is_expired(now)
            && self.user_ref.as_ref().is_none_or(|user| user == user_ref)
    }

    pub fn is_expired(&self, now: OffsetDateTime) -> bool {
        self.expires_at.is_some_and(|expires_at| expires_at <= now)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerInviteUse {
    pub user_ref: UserRef,
    #[serde(with = "time::serde::rfc3339")]
    pub used_at: OffsetDateTime,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NewServerInvite {
    /// Only lets this user, who must already exist, join, once.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_ref: Option<UserRef>,
    /// Unlimited if absent, unless the invite is for one user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_uses: Option<u32>,
    /// Null for never. If omitted, it is [`SINGLE_USE_INVITE_LIFETIME`] or
    /// [`MULTI_USE_INVITE_LIFETIME`] from now.
    #[serde(
        default,
        deserialize_with = "nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub expires_at: Option<Option<Timestamp>>,
}

/// The only change to an invite other than revoking it. It can be made after
/// the invite expired, which makes it work again.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ServerInviteUpdate {
    /// Null for never.
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
}

/// A time written as RFC 3339, for where serde's `with` can't reach.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(transparent)]
pub struct Timestamp(
    #[serde(with = "time::serde::rfc3339")] pub OffsetDateTime,
);

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn new_invites_tell_never_expiring_from_the_default() {
        for wire in [
            json!({}),
            json!({"expires_at": null}),
            json!({"max_uses": 5, "expires_at": "2027-01-01T00:00:00Z"}),
        ] {
            let invite: NewServerInvite =
                serde_json::from_value(wire.clone()).unwrap();
            assert_eq!(serde_json::to_value(invite).unwrap(), wire);
        }
    }

    #[test]
    fn invite_updates_always_say_when_they_expire() {
        assert!(
            serde_json::from_value::<ServerInviteUpdate>(json!({})).is_err()
        );
        let update: ServerInviteUpdate =
            serde_json::from_value(json!({"expires_at": null})).unwrap();
        assert_eq!(update.expires_at, None);
    }
}
