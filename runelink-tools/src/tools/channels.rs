use futures_util::{StreamExt, stream};
use runelink_client::requests;
use runelink_types::{
    DmChannel, DmChannelContent, DmChannelKind, NewDmChannel, NewServerChannel,
    ServerChannel, ServerChannelKind, ServerChannelRef, ServerRef,
    TextChannelRef, UserRef,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{MAX_CONCURRENT_REQUESTS, UserView};
use crate::{Effect, Result, Session, Tool, text::Text};

/// List the channels of a server. Text channels hold messages, forums hold
/// posts, which are threads, documents hold a page of text, which no tool can
/// read yet, and categories group other channels.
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

/// Create a channel in a server, which only its admins can.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateChannel {
    server_ref: Text<ServerRef>,
    title: String,
    description: Option<String>,
    /// `text` by default.
    #[schemars(
        with = "Option<String>",
        extend("enum" = ["text", "category", "forum"])
    )]
    kind: Option<ServerChannelKind>,
    /// The `channel_ref` of the category to create it in, if any.
    category_ref: Option<Text<ServerChannelRef>>,
}

impl Tool for CreateChannel {
    const NAME: &'static str = "create_channel";
    const EFFECT: Effect = Effect::Create;
    type Output = ChannelView;

    async fn run(self, session: &Session) -> Result<ChannelView> {
        let channel = requests::channels::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            &NewServerChannel {
                kind: self.kind.unwrap_or(ServerChannelKind::Text),
                title: self.title,
                description: self.description,
                metadata: None,
                parent_channel_id: self
                    .category_ref
                    .map(|category_ref| category_ref.0.id),
            },
        )
        .await?;
        Ok(channel.into())
    }
}

/// List your direct message (DM) channels, with one other user or a group.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListDms {}

#[derive(Serialize)]
pub struct Dm {
    pub text_channel_ref: Text<TextChannelRef>,
    pub kind: DmChannelKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Left out for a group whose host can't be reached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_users: Option<Vec<UserView>>,
}

impl Dm {
    pub async fn fetch(session: &Session, dm_channel: DmChannel) -> Self {
        Self {
            text_channel_ref: Text(dm_channel.text_channel_ref()),
            kind: dm_channel.kind(),
            title: dm_channel.title().map(Into::into),
            other_users: fetch_other_users(session, &dm_channel).await,
        }
    }
}

async fn fetch_other_users(
    session: &Session,
    dm_channel: &DmChannel,
) -> Option<Vec<UserView>> {
    let Session {
        client,
        api_url,
        access_token,
        user_ref: own_ref,
    } = session;
    match &dm_channel.content {
        DmChannelContent::OneToOne { user_refs } => {
            let user_ref = user_refs.iter().find(|user| *user != own_ref)?;
            let user = requests::users::fetch_by_ref(
                client,
                api_url,
                user_ref.clone(),
            )
            .await;
            Some(vec![user.map_or_else(
                |_| UserView {
                    user_ref: Text(user_ref.clone()),
                    display_name: None,
                },
                Into::into,
            )])
        }
        DmChannelContent::Group { .. } => {
            let members = requests::dm_channels::fetch_members(
                client,
                api_url,
                access_token,
                &dm_channel.to_ref(),
            )
            .await
            .ok()?;
            Some(
                members
                    .into_iter()
                    .map(|member| UserView::from(member.user))
                    .filter(|user| user.user_ref.0 != *own_ref)
                    .collect(),
            )
        }
    }
}

impl Tool for ListDms {
    const NAME: &'static str = "list_dms";
    const EFFECT: Effect = Effect::Read;
    type Output = Vec<Dm>;

    async fn run(self, session: &Session) -> Result<Vec<Dm>> {
        let dms = stream::iter(fetch_dm_channels(session).await?)
            .map(|dm_channel| Dm::fetch(session, dm_channel))
            .buffered(MAX_CONCURRENT_REQUESTS)
            .collect()
            .await;
        Ok(dms)
    }
}

/// Get your direct message (DM) channel with a user, opening one if there is
/// none.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenDm {
    /// The other user, as `name@host`.
    user_ref: Text<UserRef>,
}

impl Tool for OpenDm {
    const NAME: &'static str = "open_dm";
    const EFFECT: Effect = Effect::Update;
    type Output = Dm;

    async fn run(self, session: &Session) -> Result<Dm> {
        let Text(user_ref) = self.user_ref;
        // Not one with someone else if a model gives the user's own reference
        let is_with_user = |dm_channel: &DmChannel| {
            matches!(
                &dm_channel.content,
                DmChannelContent::OneToOne { user_refs }
                    if user_ref != session.user_ref
                        && user_refs.contains(&user_ref)
            )
        };
        // Two users can have several, of which clients use the first
        let existing = fetch_dm_channels(session)
            .await?
            .into_iter()
            .filter(is_with_user)
            .min_by_key(|dm_channel| {
                let id = dm_channel.id.as_uuid();
                (dm_channel.created_at, dm_channel.host.to_string(), id)
            });
        let dm_channel = match existing {
            Some(dm_channel) => dm_channel,
            None => {
                create_dm(session, NewDmChannel::OneToOne { user_ref }).await?
            }
        };
        Ok(Dm::fetch(session, dm_channel).await)
    }
}

/// Create a group direct message (DM) channel with several users.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateGroupDm {
    /// The other users, as `name@host`.
    #[schemars(length(min = 1))]
    user_refs: Vec<Text<UserRef>>,
    title: Option<String>,
}

impl Tool for CreateGroupDm {
    const NAME: &'static str = "create_group_dm";
    const EFFECT: Effect = Effect::Create;
    type Output = Dm;

    async fn run(self, session: &Session) -> Result<Dm> {
        let new_dm_channel = NewDmChannel::Group {
            title: self.title,
            user_refs: self.user_refs.into_iter().map(|user| user.0).collect(),
        };
        let dm_channel = create_dm(session, new_dm_channel).await?;
        Ok(Dm::fetch(session, dm_channel).await)
    }
}

async fn create_dm(
    session: &Session,
    new_dm_channel: NewDmChannel,
) -> Result<DmChannel> {
    Ok(requests::dm_channels::create(
        &session.client,
        &session.api_url,
        &session.access_token,
        &new_dm_channel,
        None,
    )
    .await?)
}

/// The DM channels that the user is in.
pub async fn fetch_dm_channels(
    session: &Session,
) -> runelink_client::Result<Vec<DmChannel>> {
    let memberships = requests::dm_channels::fetch_by_user(
        &session.client,
        &session.api_url,
        &session.access_token,
        &session.user_ref,
    )
    .await?;
    Ok(memberships
        .into_iter()
        .map(|membership| membership.dm_channel)
        .collect())
}
