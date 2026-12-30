use runelink_client::requests;
use runelink_types::{
    Host, NewServerMembership, ServerMember, ServerMembershipUpdate, ServerRef,
    ServerRole, UserRef,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Done, UserView, profiles::ProfileView};
use crate::{Effect, Result, Session, Tool, text::Text};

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
    /// What the server shows in place of their own profile.
    #[serde(skip_serializing_if = "Option::is_none")]
    server_profile: Option<ProfileView>,
    role: ServerRole,
}

impl Member {
    pub fn new(host: &Host, member: ServerMember) -> Self {
        Self {
            user: member.user.into(),
            server_profile: member
                .profile
                .map(|profile| ProfileView::new(host, profile)),
            role: member.role,
        }
    }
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
            .map(|member| Member::new(&self.server_ref.0.host, member))
            .collect())
    }
}

/// Add a user of your host to a server on it without an invite. Host admins
/// only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddServerMember {
    server_ref: Text<ServerRef>,
    user_ref: Text<UserRef>,
}

impl Tool for AddServerMember {
    const NAME: &'static str = "add_server_member";
    const EFFECT: Effect = Effect::Update;
    type Output = Member;

    async fn run(self, session: &Session) -> Result<Member> {
        let membership = requests::memberships::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &NewServerMembership {
                user_ref: self.user_ref.0,
                server_ref: self.server_ref.0,
                invite_code: None,
            },
        )
        .await?;
        Ok(Member::new(
            &membership.server.host.clone(),
            membership.into(),
        ))
    }
}

/// Change a server member's role. Server admins only. If no admin is left,
/// only a host admin can fix that.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetServerMemberRole {
    server_ref: Text<ServerRef>,
    user_ref: Text<UserRef>,
    #[schemars(with = "String", extend("enum" = ["member", "admin"]))]
    role: ServerRole,
}

impl Tool for SetServerMemberRole {
    const NAME: &'static str = "set_server_member_role";
    const EFFECT: Effect = Effect::Destroy;
    type Output = Member;

    async fn run(self, session: &Session) -> Result<Member> {
        let membership = requests::memberships::update(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            &self.user_ref.0,
            &ServerMembershipUpdate { role: self.role },
        )
        .await?;
        Ok(Member::new(&self.server_ref.0.host, membership.into()))
    }
}

/// Remove a member from a server, or yourself to leave. Server admins only,
/// except to leave. They can join again, unlike with `ban_from_server`.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveServerMember {
    server_ref: Text<ServerRef>,
    user_ref: Text<UserRef>,
}

impl Tool for RemoveServerMember {
    const NAME: &'static str = "remove_server_member";
    const EFFECT: Effect = Effect::Destroy;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::memberships::delete(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            self.user_ref.0,
        )
        .await?;
        Ok(Done { done: true })
    }
}
