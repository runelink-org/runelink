use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::{host::Host, user::UserRef};

/// Who a server's ban keeps out: a user, or everyone on a host.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ServerBanTarget {
    pub host: Host,
    /// Everyone on the host if absent.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_name: Option<String>,
}

impl ServerBanTarget {
    pub fn covers(&self, user_ref: &UserRef) -> bool {
        self.host == user_ref.host
            && self
                .user_name
                .as_ref()
                .is_none_or(|name| *name == user_ref.name)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerBan {
    pub target: ServerBanTarget,
    pub creator: UserRef,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
}
