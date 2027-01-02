use runelink_client::{requests, ws::HostErrorKind};
use runelink_types::{
    Host, NewServer, NewServerMembership, Server, ServerMembership, ServerMove,
    ServerPreview, ServerRef, ServerRole, ServerUpdate, ServerVisibility,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{Done, text_patch};
use crate::{Effect, Result, Session, Tool, text::Text};

/// List the servers you are in, in the order you keep them.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListServers {}

#[derive(Serialize)]
pub struct ServerView {
    server_ref: Text<ServerRef>,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    visibility: ServerVisibility,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    invited: bool,
    /// Left out, like `updated_at`, if you aren't allowed to see it.
    #[serde(skip_serializing_if = "Option::is_none")]
    discoverable: Option<bool>,
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    updated_at: Option<OffsetDateTime>,
    /// Left out where it isn't known.
    #[serde(skip_serializing_if = "Option::is_none")]
    your_role: Option<ServerRole>,
}

impl From<ServerPreview> for ServerView {
    fn from(server: ServerPreview) -> Self {
        Self {
            server_ref: Text(server.to_ref()),
            title: server.title,
            description: server.description,
            visibility: server.visibility,
            invited: server.invited,
            discoverable: None,
            updated_at: None,
            your_role: None,
        }
    }
}

impl From<Server> for ServerView {
    fn from(server: Server) -> Self {
        Self {
            discoverable: Some(server.discoverable),
            updated_at: Some(server.updated_at),
            ..ServerPreview::from(server).into()
        }
    }
}

impl From<ServerMembership> for ServerView {
    fn from(membership: ServerMembership) -> Self {
        Self {
            your_role: Some(membership.role),
            ..membership.server.into()
        }
    }
}

impl Tool for ListServers {
    const NAME: &'static str = "list_servers";
    const EFFECT: Effect = Effect::Read;
    type Output = Vec<ServerView>;

    async fn run(self, session: &Session) -> Result<Vec<ServerView>> {
        let memberships = requests::memberships::fetch_by_user(
            &session.client,
            &session.api_url,
            &session.access_token,
            session.user_ref.clone(),
        )
        .await?;
        Ok(memberships.into_iter().map(Into::into).collect())
    }
}

/// List the servers that a host shows to everyone. Those with `invited` are
/// private, but you can join them without a code.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindServers {
    /// Yours by default.
    host: Option<Text<Host>>,
}

impl Tool for FindServers {
    const NAME: &'static str = "find_servers";
    const EFFECT: Effect = Effect::Read;
    type Output = Vec<ServerView>;

    async fn run(self, session: &Session) -> Result<Vec<ServerView>> {
        let servers = requests::servers::fetch_discoverable(
            &session.client,
            &session.api_url,
            Some(&session.access_token),
            self.host.as_ref().map(|host| &host.0),
        )
        .await?;
        Ok(servers.into_iter().map(Into::into).collect())
    }
}

/// Get a server that you are in or can join.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetServer {
    server_ref: Text<ServerRef>,
    /// If you need one to join it.
    invite_code: Option<String>,
}

impl Tool for GetServer {
    const NAME: &'static str = "get_server";
    const EFFECT: Effect = Effect::Read;
    type Output = ServerView;

    async fn run(self, session: &Session) -> Result<ServerView> {
        let server = requests::servers::fetch_by_id(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
        )
        .await;
        match server {
            // Which they may still be invited to
            Err(error)
                if error.is_host_error(&HostErrorKind::Forbidden)
                    || error.is_host_error(&HostErrorKind::NotFound) =>
            {
                let server = requests::servers::fetch_preview(
                    &session.client,
                    &session.api_url,
                    &session.access_token,
                    &self.server_ref.0,
                    self.invite_code.as_deref().filter(|code| !code.is_empty()),
                )
                .await?;
                Ok(server.into())
            }
            server => Ok(server?.into()),
        }
    }
}

/// Create a server, with you as its admin.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateServer {
    title: String,
    description: Option<String>,
    /// Anyone can join a `public` server, but a `private` one needs an invite.
    #[schemars(with = "String", extend("enum" = ["public", "private"]))]
    visibility: ServerVisibility,
    /// Whether `find_servers` lists it. By default if public.
    discoverable: Option<bool>,
    /// Don't create a `general` channel.
    #[serde(default)]
    no_default_channels: bool,
    /// Yours by default.
    host: Option<Text<Host>>,
}

impl Tool for CreateServer {
    const NAME: &'static str = "create_server";
    const EFFECT: Effect = Effect::Create;
    type Output = ServerView;

    async fn run(self, session: &Session) -> Result<ServerView> {
        let server = requests::servers::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &NewServer {
                title: self.title,
                description: self.description.filter(|text| !text.is_empty()),
                visibility: self.visibility,
                discoverable: self.discoverable,
                default_channels: !self.no_default_channels,
            },
            self.host.as_ref().map(|host| &host.0),
        )
        .await?;
        Ok(server.into())
    }
}

/// Edit a server. Server admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateServer {
    server_ref: Text<ServerRef>,
    /// From `get_server` or `list_servers`.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    updated_at: OffsetDateTime,
    title: Option<String>,
    /// Empty to remove it.
    description: Option<String>,
    #[schemars(
        with = "Option<String>",
        extend("enum" = ["public", "private"])
    )]
    visibility: Option<ServerVisibility>,
    /// Whether `find_servers` lists it. A new visibility resets it.
    discoverable: Option<bool>,
}

impl Tool for UpdateServer {
    const NAME: &'static str = "update_server";
    const EFFECT: Effect = Effect::Destroy;
    type Output = ServerView;

    async fn run(self, session: &Session) -> Result<ServerView> {
        let server = requests::servers::update(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            &ServerUpdate {
                expected_updated_at: self.updated_at,
                title: self.title,
                description: text_patch(self.description),
                visibility: self.visibility,
                discoverable: self.discoverable,
            },
        )
        .await?;
        Ok(server.into())
    }
}

/// Delete a server and everything in it for good. Server admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteServer {
    server_ref: Text<ServerRef>,
}

impl Tool for DeleteServer {
    const NAME: &'static str = "delete_server";
    const EFFECT: Effect = Effect::Destroy;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::servers::delete(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
        )
        .await?;
        Ok(Done { done: true })
    }
}

/// Join a server.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct JoinServer {
    server_ref: Text<ServerRef>,
    /// Needed for private servers, unless you were invited by name.
    invite_code: Option<String>,
}

impl Tool for JoinServer {
    const NAME: &'static str = "join_server";
    const EFFECT: Effect = Effect::Update;
    type Output = ServerView;

    async fn run(self, session: &Session) -> Result<ServerView> {
        let membership = requests::memberships::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &NewServerMembership {
                user_ref: session.user_ref.clone(),
                server_ref: self.server_ref.0,
                invite_code: self.invite_code.filter(|code| !code.is_empty()),
            },
        )
        .await?;
        Ok(ServerMembership::from(membership).into())
    }
}

/// Move a server among those you are in, which only changes the order you see
/// them in. Returns all of them in their new order.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveServer {
    server_ref: Text<ServerRef>,
    /// Its place among your servers, from 0. Last by default.
    index: Option<u32>,
}

impl Tool for MoveServer {
    const NAME: &'static str = "move_server";
    const EFFECT: Effect = Effect::Update;
    type Output = Vec<Text<ServerRef>>;

    async fn run(self, session: &Session) -> Result<Vec<Text<ServerRef>>> {
        let server_refs = requests::servers::move_server(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            &ServerMove {
                index: self.index.unwrap_or(u32::MAX),
            },
        )
        .await?;
        Ok(server_refs.into_iter().map(Text).collect())
    }
}
