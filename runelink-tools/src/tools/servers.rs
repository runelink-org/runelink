use runelink_client::requests;
use runelink_types::{
    Host, NewServerMembership, ServerPreview, ServerRef, ServerRole,
    ServerVisibility,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::UserView;
use crate::{Effect, Result, Session, Tool, text::Text};

/// Get the user that you act as.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetMe {}

impl Tool for GetMe {
    const NAME: &'static str = "get_me";
    const EFFECT: Effect = Effect::Read;
    type Output = UserView;

    async fn run(self, session: &Session) -> Result<UserView> {
        let user = requests::users::fetch_by_ref(
            &session.client,
            &session.api_url,
            session.user_ref.clone(),
        )
        .await?;
        Ok(user.into())
    }
}

/// List the servers you are in.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListServers {}

#[derive(Serialize)]
pub struct JoinedServer {
    #[serde(flatten)]
    server: ServerView,
    your_role: ServerRole,
}

#[derive(Serialize)]
pub struct ServerView {
    server_ref: Text<ServerRef>,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    visibility: ServerVisibility,
}

impl From<ServerPreview> for ServerView {
    fn from(server: ServerPreview) -> Self {
        Self {
            server_ref: Text(server.to_ref()),
            title: server.title,
            description: server.description,
            visibility: server.visibility,
        }
    }
}

impl Tool for ListServers {
    const NAME: &'static str = "list_servers";
    const EFFECT: Effect = Effect::Read;
    type Output = Vec<JoinedServer>;

    async fn run(self, session: &Session) -> Result<Vec<JoinedServer>> {
        let memberships = requests::memberships::fetch_by_user(
            &session.client,
            &session.api_url,
            &session.access_token,
            session.user_ref.clone(),
        )
        .await?;
        Ok(memberships
            .into_iter()
            .map(|membership| JoinedServer {
                server: ServerPreview::from(membership.server).into(),
                your_role: membership.role,
            })
            .collect())
    }
}

/// List the servers that a host shows to everyone, which you may not be in.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FindServers {
    /// Such as `example.com`. Your own host by default.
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
            self.host.as_ref().map(|host| &host.0),
        )
        .await?;
        Ok(servers.into_iter().map(Into::into).collect())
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
    type Output = JoinedServer;

    async fn run(self, session: &Session) -> Result<JoinedServer> {
        let membership = requests::memberships::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &NewServerMembership {
                user_ref: session.user_ref.clone(),
                server_ref: self.server_ref.0,
                invite_code: self.invite_code,
            },
        )
        .await?;
        Ok(JoinedServer {
            server: ServerPreview::from(membership.server).into(),
            your_role: membership.role,
        })
    }
}

/// List the members of a server.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListServerMembers {
    server_ref: Text<ServerRef>,
}

#[derive(Serialize)]
pub struct Member {
    #[serde(flatten)]
    user: UserView,
    role: ServerRole,
}

impl Tool for ListServerMembers {
    const NAME: &'static str = "list_server_members";
    const EFFECT: Effect = Effect::Read;
    type Output = Vec<Member>;

    async fn run(self, session: &Session) -> Result<Vec<Member>> {
        let members = requests::memberships::fetch_members_by_server(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
        )
        .await?;
        Ok(members
            .into_iter()
            .map(|member| Member {
                user: member.user.into(),
                role: member.role,
            })
            .collect())
    }
}
