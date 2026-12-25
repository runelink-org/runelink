use serde::{Deserialize, Serialize};
use std::fmt;
use time::OffsetDateTime;

use crate::{
    channel::{TextChannelId, TextChannelRef},
    host::Host,
    user::{User, UserRef},
};

pub use crate::ids::{DmChannelId, DmChannelRef};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
#[cfg_attr(feature = "sqlx", derive(sqlx::Type))]
#[cfg_attr(
    feature = "sqlx",
    sqlx(type_name = "text", rename_all = "snake_case")
)]
pub enum DmChannelKind {
    /// Between two users, whose members never change.
    OneToOne,
    /// Members can be added, leave, or be removed, and admins can set its
    /// title.
    Group,
}

/// A one-to-one or group direct message channel. Its owning host need not be
/// any member's home host.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DmChannel {
    pub id: DmChannelId,
    pub host: Host,
    #[serde(flatten)]
    pub content: DmChannelContent,
    /// The text channel that holds its messages, on the same host.
    pub text_channel_id: TextChannelId,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DmChannelContent {
    /// Between the two users, which never change.
    OneToOne { user_refs: [UserRef; 2] },
    Group {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
    },
}

/// A new DM channel with the requesting user, who becomes a group's first
/// admin.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum NewDmChannel {
    OneToOne {
        /// The other user.
        user_ref: UserRef,
    },
    Group {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        title: Option<String>,
        /// The other users.
        user_refs: Vec<UserRef>,
    },
}

/// Changes to a group DM channel's title, with optimistic concurrency. An
/// omitted title is unchanged, and an explicit null clears it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DmChannelUpdate {
    #[serde(with = "time::serde::rfc3339")]
    pub expected_updated_at: OffsetDateTime,
    #[serde(
        default,
        deserialize_with = "crate::edit::nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub title: Option<Option<String>>,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "sqlx", derive(sqlx::Type))]
#[cfg_attr(
    feature = "sqlx",
    sqlx(type_name = "dm_channel_role", rename_all = "lowercase")
)]
pub enum DmChannelRole {
    Member,
    /// Can set a group's title, remove its members, and change their roles.
    Admin,
}

/// A user's membership of a DM channel, as their home host lists it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DmChannelMembership {
    pub dm_channel: DmChannel,
    pub user_ref: UserRef,
    pub role: DmChannelRole,
    #[serde(with = "time::serde::rfc3339")]
    pub joined_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub synced_at: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct FullDmChannelMembership {
    pub dm_channel: DmChannel,
    pub user: User,
    pub role: DmChannelRole,
    #[serde(with = "time::serde::rfc3339")]
    pub joined_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339::option")]
    pub synced_at: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct DmChannelMember {
    pub user: User,
    pub role: DmChannelRole,
    #[serde(with = "time::serde::rfc3339")]
    pub joined_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Adds a member to a group DM channel.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewDmChannelMembership {
    pub dm_channel_ref: DmChannelRef,
    pub user_ref: UserRef,
    pub role: DmChannelRole,
}

/// Changes to a member of a group DM channel.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DmChannelMembershipUpdate {
    pub role: DmChannelRole,
}

impl DmChannel {
    pub fn to_ref(&self) -> DmChannelRef {
        DmChannelRef::new(self.host.clone(), self.id)
    }

    pub fn kind(&self) -> DmChannelKind {
        match self.content {
            DmChannelContent::OneToOne { .. } => DmChannelKind::OneToOne,
            DmChannelContent::Group { .. } => DmChannelKind::Group,
        }
    }

    pub fn text_channel_ref(&self) -> TextChannelRef {
        TextChannelRef::new(self.host.clone(), self.text_channel_id)
    }

    /// A group's title, if it has one.
    pub fn title(&self) -> Option<&str> {
        match &self.content {
            DmChannelContent::OneToOne { .. } => None,
            DmChannelContent::Group { title } => title.as_deref(),
        }
    }
}

impl fmt::Display for DmChannelKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::OneToOne => "one-to-one",
            Self::Group => "group",
        })
    }
}

impl From<FullDmChannelMembership> for DmChannelMembership {
    fn from(full: FullDmChannelMembership) -> Self {
        Self {
            dm_channel: full.dm_channel,
            user_ref: full.user.as_ref(),
            role: full.role,
            joined_at: full.joined_at,
            updated_at: full.updated_at,
            synced_at: full.synced_at,
        }
    }
}

impl From<FullDmChannelMembership> for DmChannelMember {
    fn from(full: FullDmChannelMembership) -> Self {
        Self {
            user: full.user,
            role: full.role,
            joined_at: full.joined_at,
            updated_at: full.updated_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dm_channels_have_stable_wire_shapes() {
        let id = DmChannelId::new();
        let text_channel_id = TextChannelId::new();
        let dm_channel = |content| DmChannel {
            id,
            host: Host::parse("a.example").unwrap(),
            content,
            text_channel_id,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        };
        let wire = |extra: serde_json::Value| {
            let mut wire = json!({
                "id": id.as_uuid().to_string(),
                "host": "a.example",
                "text_channel_id": text_channel_id.as_uuid().to_string(),
                "created_at": "1970-01-01T00:00:00Z",
                "updated_at": "1970-01-01T00:00:00Z",
            });
            wire.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            wire
        };
        let user_refs = [
            UserRef::parse_subject("alice@b.example").unwrap(),
            UserRef::parse_subject("bob@c.example").unwrap(),
        ];
        for (content, extra) in [
            (
                DmChannelContent::OneToOne { user_refs },
                json!({
                    "kind": "one_to_one",
                    "user_refs": [
                        { "name": "alice", "host": "b.example" },
                        { "name": "bob", "host": "c.example" },
                    ],
                }),
            ),
            (
                DmChannelContent::Group { title: None },
                json!({ "kind": "group" }),
            ),
            (
                DmChannelContent::Group {
                    title: Some("Plans".into()),
                },
                json!({ "kind": "group", "title": "Plans" }),
            ),
        ] {
            let dm_channel = dm_channel(content);
            assert_eq!(serde_json::to_value(&dm_channel).unwrap(), wire(extra));
            assert_eq!(
                serde_json::from_value::<DmChannel>(wire(
                    serde_json::to_value(&dm_channel.content).unwrap()
                ))
                .unwrap(),
                dm_channel
            );
        }
        let alice = json!({ "name": "alice", "host": "b.example" });
        assert_eq!(
            serde_json::from_value::<NewDmChannel>(json!({
                "kind": "one_to_one",
                "user_ref": alice,
            }))
            .unwrap(),
            NewDmChannel::OneToOne {
                user_ref: UserRef::parse_subject("alice@b.example").unwrap(),
            }
        );
        assert_eq!(
            serde_json::from_value::<NewDmChannel>(json!({
                "kind": "group",
                "user_refs": [alice],
            }))
            .unwrap(),
            NewDmChannel::Group {
                title: None,
                user_refs: vec![
                    UserRef::parse_subject("alice@b.example").unwrap()
                ],
            }
        );
    }

    #[test]
    fn title_patch_preserves_missing_null_and_value() {
        for value in [json!({}), json!({"title": null}), json!({"title": "x"})]
        {
            let mut wire = value;
            wire["expected_updated_at"] = json!("2026-11-30T00:00:00Z");
            let update: DmChannelUpdate =
                serde_json::from_value(wire.clone()).unwrap();
            assert_eq!(serde_json::to_value(update).unwrap(), wire);
        }
    }
}
