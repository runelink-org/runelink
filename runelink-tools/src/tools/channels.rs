use runelink_client::requests;
use runelink_types::{
    NewServerChannel, ServerChannel, ServerChannelKind, ServerChannelMove,
    ServerChannelRef, ServerChannelUpdate, ServerRef, TextChannelRef,
    metadata::Metadata,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{Done, is_empty, metadata_patch, text_patch};
use crate::{
    Effect, Result, Session, Tool,
    text::{OrNone, Text, id_on},
};

/// List the channels of a server, in order within each category. Text channels
/// hold messages, forums hold posts, which are threads, documents hold text,
/// voice channels hold calls, and categories group other channels.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListChannels {
    server_ref: Text<ServerRef>,
}

#[derive(Serialize)]
pub struct ChannelView {
    channel_ref: Text<ServerChannelRef>,
    kind: ServerChannelKind,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    /// The category it is in.
    #[serde(skip_serializing_if = "Option::is_none")]
    category_ref: Option<Text<ServerChannelRef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    text_channel_ref: Option<Text<TextChannelRef>>,
    #[serde(skip_serializing_if = "is_empty")]
    metadata: Option<Metadata>,
    #[serde(with = "time::serde::rfc3339")]
    updated_at: OffsetDateTime,
}

impl From<ServerChannel> for ChannelView {
    fn from(channel: ServerChannel) -> Self {
        Self {
            channel_ref: Text(channel.to_ref()),
            kind: channel.kind(),
            category_ref: channel.parent_channel_id.map(|id| {
                Text(ServerChannelRef::new(channel.host.clone(), id))
            }),
            // A forum's own messages are its posts' starters, which
            // `list_threads` gives.
            text_channel_ref: channel
                .text_channel_ref()
                .filter(|_| channel.is_text())
                .map(Text),
            title: channel.title,
            description: channel.description,
            metadata: channel.metadata,
            updated_at: channel.updated_at,
        }
    }
}

impl Tool for ListChannels {
    const NAME: &'static str = "list_channels";
    const EFFECT: Effect = Effect::Read;
    type Output = Vec<ChannelView>;

    async fn run(self, session: &Session) -> Result<Vec<ChannelView>> {
        let channels = requests::channels::fetch_by_server(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
        )
        .await?;
        Ok(channels.into_iter().map(Into::into).collect())
    }
}

/// Get a channel and the server it is in.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetChannel {
    channel_ref: Text<ServerChannelRef>,
}

#[derive(Serialize)]
pub struct FoundChannel {
    server_ref: Text<ServerRef>,
    #[serde(flatten)]
    channel: ChannelView,
}

impl Tool for GetChannel {
    const NAME: &'static str = "get_channel";
    const EFFECT: Effect = Effect::Read;
    type Output = FoundChannel;

    async fn run(self, session: &Session) -> Result<FoundChannel> {
        let channel = requests::channels::fetch_by_id(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.channel_ref.0,
        )
        .await?;
        Ok(FoundChannel {
            server_ref: Text(channel.server_ref()),
            channel: channel.into(),
        })
    }
}

/// Create a channel in a server. Server admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateChannel {
    server_ref: Text<ServerRef>,
    title: String,
    description: Option<String>,
    /// `text` by default.
    #[schemars(
        with = "Option<String>",
        extend("enum" = ["text", "category", "forum", "document", "voice"])
    )]
    kind: Option<ServerChannelKind>,
    /// The `channel_ref` of a category to put it in.
    category_ref: Option<Text<ServerChannelRef>>,
    /// Data for apps.
    metadata: Option<Metadata>,
}

impl Tool for CreateChannel {
    const NAME: &'static str = "create_channel";
    const EFFECT: Effect = Effect::Create;
    type Output = ChannelView;

    async fn run(self, session: &Session) -> Result<ChannelView> {
        let host = &self.server_ref.0.host;
        let parent_channel_id = self
            .category_ref
            .map(|Text(category_ref)| id_on(host, "category_ref", category_ref))
            .transpose()?;
        let channel = requests::channels::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            &NewServerChannel {
                kind: self.kind.unwrap_or(ServerChannelKind::Text),
                title: self.title,
                description: self.description.filter(|text| !text.is_empty()),
                metadata: self.metadata,
                parent_channel_id,
            },
        )
        .await?;
        Ok(channel.into())
    }
}

/// Edit a channel, but not the text of a document, which `update_document`
/// does. Server admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateChannel {
    channel_ref: Text<ServerChannelRef>,
    /// From `list_channels`.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    updated_at: OffsetDateTime,
    title: Option<String>,
    /// Empty to remove it.
    description: Option<String>,
    /// Replaces all of it. Empty to remove it.
    metadata: Option<Metadata>,
}

impl Tool for UpdateChannel {
    const NAME: &'static str = "update_channel";
    const EFFECT: Effect = Effect::Destroy;
    type Output = ChannelView;

    async fn run(self, session: &Session) -> Result<ChannelView> {
        let channel = requests::channels::update(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.channel_ref.0,
            &ServerChannelUpdate {
                expected_updated_at: self.updated_at,
                title: self.title,
                description: text_patch(self.description),
                metadata: metadata_patch(self.metadata),
            },
        )
        .await?;
        Ok(channel.into())
    }
}

/// Move a channel within its server. Server admins only. A category moves with
/// its channels. Returns only the channels that changed.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveChannel {
    channel_ref: Text<ServerChannelRef>,
    /// The `channel_ref` of the category to put it in, even if it is already
    /// there, or empty for none.
    // Not optional, so that leaving it out doesn't take it out of its category
    category_ref: Text<OrNone<ServerChannelRef>>,
    /// Its place in the category, from 0. Last by default.
    index: Option<u32>,
}

impl Tool for MoveChannel {
    const NAME: &'static str = "move_channel";
    const EFFECT: Effect = Effect::Update;
    type Output = Vec<ChannelView>;

    async fn run(self, session: &Session) -> Result<Vec<ChannelView>> {
        let host = &self.channel_ref.0.host;
        let Text(OrNone(category_ref)) = self.category_ref;
        let parent_channel_id = category_ref
            .map(|category_ref| id_on(host, "category_ref", category_ref))
            .transpose()?;
        let channels = requests::channels::move_channel(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.channel_ref.0,
            &ServerChannelMove {
                parent_channel_id,
                index: self.index.unwrap_or(u32::MAX),
            },
        )
        .await?;
        Ok(channels.into_iter().map(Into::into).collect())
    }
}

/// Delete a channel and everything in it for good, or an empty category.
/// Server admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteChannel {
    channel_ref: Text<ServerChannelRef>,
}

impl Tool for DeleteChannel {
    const NAME: &'static str = "delete_channel";
    const EFFECT: Effect = Effect::Destroy;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::channels::delete(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.channel_ref.0,
        )
        .await?;
        Ok(Done { done: true })
    }
}
