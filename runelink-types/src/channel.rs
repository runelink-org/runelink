use serde::{Deserialize, Serialize};
use std::fmt;
use time::OffsetDateTime;

use crate::{
    host::Host,
    ids::{DmChannelId, DmChannelRef, ResourceRef, ServerId, ServerRef},
    metadata::Metadata,
};

pub use crate::ids::{
    ServerChannelId, ServerChannelRef, TextChannelId, TextChannelRef,
    VoiceChannelId, VoiceChannelRef,
};

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
#[cfg_attr(feature = "sqlx", derive(sqlx::Type))]
#[cfg_attr(
    feature = "sqlx",
    sqlx(type_name = "text", rename_all = "lowercase")
)]
pub enum ServerChannelKind {
    /// Owns exactly one underlying text channel.
    Text,
    /// Groups other server channels and owns no underlying channel.
    Category,
    /// Holds posts, each a titled thread created along with its starter
    /// message. Owns exactly one underlying text channel, which holds only
    /// those starter messages.
    Forum,
    /// Holds a single [`Document`](crate::document::Document) and owns no
    /// underlying channel.
    Document,
    /// Holds calls. Owns exactly one underlying voice channel.
    Voice,
}

/// A channel in a server's category tree.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerChannel {
    pub id: ServerChannelId,
    /// The host of the channel's server.
    pub host: Host,
    pub server_id: ServerId,
    #[serde(flatten)]
    pub content: ServerChannelContent,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    /// The parent category, or `None` at the server root.
    pub parent_channel_id: Option<ServerChannelId>,
    /// Ordering among siblings, by `position` then `id`.
    pub position: i32,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ServerChannelContent {
    Text { text_channel_id: TextChannelId },
    Category,
    Forum { text_channel_id: TextChannelId },
    Document,
    Voice { voice_channel_id: VoiceChannelId },
}

/// What owns a text channel on its host: a server channel of a server, or a
/// DM channel. Hosts name it in updates about the text channel so that peers
/// know whom to send them to. On the wire it is exactly one of `server_id` or
/// `dm_channel_id`, so it is flattened into what holds it.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawTextChannelOwner", into = "RawTextChannelOwner")]
pub enum TextChannelOwner {
    Server(ServerId),
    DmChannel(DmChannelId),
}

#[derive(Serialize, Deserialize)]
struct RawTextChannelOwner {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    server_id: Option<ServerId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dm_channel_id: Option<DmChannelId>,
}

impl TryFrom<RawTextChannelOwner> for TextChannelOwner {
    type Error = &'static str;

    fn try_from(raw: RawTextChannelOwner) -> Result<Self, Self::Error> {
        match (raw.server_id, raw.dm_channel_id) {
            (Some(server_id), None) => Ok(Self::Server(server_id)),
            (None, Some(dm_channel_id)) => Ok(Self::DmChannel(dm_channel_id)),
            _ => Err("expected exactly one of server_id or dm_channel_id"),
        }
    }
}

impl From<TextChannelOwner> for RawTextChannelOwner {
    fn from(owner: TextChannelOwner) -> Self {
        match owner {
            TextChannelOwner::Server(server_id) => Self {
                server_id: Some(server_id),
                dm_channel_id: None,
            },
            TextChannelOwner::DmChannel(dm_channel_id) => Self {
                server_id: None,
                dm_channel_id: Some(dm_channel_id),
            },
        }
    }
}

/// A server or DM channel that owns text channels, with its host.
pub type TextChannelOwnerRef = ResourceRef<TextChannelOwner>;

impl From<ServerRef> for TextChannelOwnerRef {
    fn from(server_ref: ServerRef) -> Self {
        Self::new(server_ref.host, TextChannelOwner::Server(server_ref.id))
    }
}

impl From<DmChannelRef> for TextChannelOwnerRef {
    fn from(dm_channel_ref: DmChannelRef) -> Self {
        Self::new(
            dm_channel_ref.host,
            TextChannelOwner::DmChannel(dm_channel_ref.id),
        )
    }
}

/// A new server channel, placed after its future siblings.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewServerChannel {
    pub kind: ServerChannelKind,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub parent_channel_id: Option<ServerChannelId>,
}

/// Moves a server channel, with its subtree, to an index among the children
/// of `parent_channel_id`. Indices past the end place it last.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct ServerChannelMove {
    pub parent_channel_id: Option<ServerChannelId>,
    pub index: u32,
}

impl ServerChannel {
    pub fn kind(&self) -> ServerChannelKind {
        match self.content {
            ServerChannelContent::Text { .. } => ServerChannelKind::Text,
            ServerChannelContent::Category => ServerChannelKind::Category,
            ServerChannelContent::Forum { .. } => ServerChannelKind::Forum,
            ServerChannelContent::Document => ServerChannelKind::Document,
            ServerChannelContent::Voice { .. } => ServerChannelKind::Voice,
        }
    }

    pub fn to_ref(&self) -> ServerChannelRef {
        ServerChannelRef::new(self.host.clone(), self.id)
    }

    pub fn server_ref(&self) -> ServerRef {
        ServerRef::new(self.host.clone(), self.server_id)
    }

    /// The text channel this channel owns, if any.
    pub fn text_channel_ref(&self) -> Option<TextChannelRef> {
        self.text_channel_id()
            .map(|id| TextChannelRef::new(self.host.clone(), id))
    }

    /// The ID of the text channel this channel owns, if any.
    pub fn text_channel_id(&self) -> Option<TextChannelId> {
        match self.content {
            ServerChannelContent::Text { text_channel_id }
            | ServerChannelContent::Forum { text_channel_id } => {
                Some(text_channel_id)
            }
            ServerChannelContent::Category
            | ServerChannelContent::Document
            | ServerChannelContent::Voice { .. } => None,
        }
    }

    /// The voice channel this channel owns, if any.
    pub fn voice_channel_ref(&self) -> Option<VoiceChannelRef> {
        self.voice_channel_id()
            .map(|id| VoiceChannelRef::new(self.host.clone(), id))
    }

    /// The ID of the voice channel this channel owns, if any.
    pub fn voice_channel_id(&self) -> Option<VoiceChannelId> {
        match self.content {
            ServerChannelContent::Voice { voice_channel_id } => {
                Some(voice_channel_id)
            }
            ServerChannelContent::Text { .. }
            | ServerChannelContent::Category
            | ServerChannelContent::Forum { .. }
            | ServerChannelContent::Document => None,
        }
    }

    pub fn is_text(&self) -> bool {
        self.kind() == ServerChannelKind::Text
    }

    pub fn is_category(&self) -> bool {
        self.kind() == ServerChannelKind::Category
    }

    pub fn is_forum(&self) -> bool {
        self.kind() == ServerChannelKind::Forum
    }

    pub fn is_document(&self) -> bool {
        self.kind() == ServerChannelKind::Document
    }

    pub fn verbose(&self) -> String {
        format!("{} ({})", self.title, self.id)
    }

    /// The ID of the underlying channel this channel owns, if any.
    pub fn raw_id(&self) -> Option<String> {
        self.text_channel_id()
            .map(|id| format!("text:{id}"))
            .or_else(|| self.voice_channel_id().map(|id| format!("voice:{id}")))
    }
}

impl fmt::Display for ServerChannel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.content {
            ServerChannelContent::Text { .. }
            | ServerChannelContent::Forum { .. } => {
                write!(f, "#{}", self.title)
            }
            ServerChannelContent::Category
            | ServerChannelContent::Document
            | ServerChannelContent::Voice { .. } => {
                write!(f, "{}", self.title)
            }
        }
    }
}

/// Editable presentation fields with optimistic concurrency.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ServerChannelUpdate {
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
    /// Omitted preserves metadata, null clears it, and an object replaces it.
    #[serde(
        default,
        deserialize_with = "crate::edit::nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub metadata: Option<Option<Metadata>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel(content: ServerChannelContent) -> ServerChannel {
        ServerChannel {
            id: ServerChannelId::new(),
            host: Host::parse("localhost").unwrap(),
            server_id: ServerId::new(),
            content,
            title: "general".into(),
            description: None,
            metadata: None,
            parent_channel_id: None,
            position: 0,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn content_is_flattened_and_round_trips() {
        use ServerChannelContent::{Category, Document, Forum, Text, Voice};
        use serde_json::json;
        let text_channel_id = TextChannelId::new();
        let voice_channel_id = VoiceChannelId::new();
        for (content, expected) in [
            (
                Text { text_channel_id },
                json!({"kind": "text", "text_channel_id": text_channel_id}),
            ),
            (Category, json!({"kind": "category"})),
            (Document, json!({"kind": "document"})),
            (
                Forum { text_channel_id },
                json!({"kind": "forum", "text_channel_id": text_channel_id}),
            ),
            (
                Voice { voice_channel_id },
                json!({"kind": "voice", "voice_channel_id": voice_channel_id}),
            ),
        ] {
            assert_eq!(serde_json::to_value(content).unwrap(), expected);
            let channel = channel(content);
            let mut wire = serde_json::to_value(&channel).unwrap();
            assert_eq!(wire["kind"], expected["kind"]);
            assert!(wire.get("content").is_none());
            assert_eq!(
                serde_json::from_value::<ServerChannel>(wire.clone()).unwrap(),
                channel
            );
            for id_field in ["text_channel_id", "voice_channel_id"] {
                assert_eq!(wire.get(id_field), expected.get(id_field));
                if wire.as_object_mut().unwrap().remove(id_field).is_none() {
                    continue;
                }
                assert!(
                    serde_json::from_value::<ServerChannel>(wire.clone())
                        .is_err()
                );
                for id in [json!(null), json!("invalid")] {
                    wire[id_field] = id;
                    assert!(
                        serde_json::from_value::<ServerChannel>(wire.clone())
                            .is_err()
                    );
                }
            }
        }
        assert_eq!(
            channel(Text { text_channel_id }).raw_id(),
            Some(format!("text:{text_channel_id}"))
        );
        assert_eq!(
            channel(Voice { voice_channel_id }).raw_id(),
            Some(format!("voice:{voice_channel_id}"))
        );
        assert_eq!(channel(Category).raw_id(), None);
    }
}
