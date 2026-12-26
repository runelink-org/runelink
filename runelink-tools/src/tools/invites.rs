use runelink_client::{requests, validation::Expiry};
use runelink_types::{
    NewServerInvite, ServerInvite, ServerInviteUpdate, ServerRef, Timestamp,
    UserRef,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::{Effect, Result, Session, Tool, text::Text};

/// Create an invite to a server. Server admins only. Anyone with its
/// `invite_code` can join, unless it is for one user, who doesn't need it.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateInvite {
    server_ref: Text<ServerRef>,
    /// The only user who can use it, who must already have an account.
    user_ref: Option<Text<UserRef>>,
    /// Unlimited by default.
    #[schemars(range(min = 1))]
    max_uses: Option<u32>,
    /// Days such as `7d`, an RFC 3339 time, or `never`. By default `30d` for a
    /// single use, or else `90d`.
    expires: Option<Text<Expiry>>,
}

#[derive(Serialize)]
pub struct InviteView {
    invite_code: String,
    /// The only user who can use it, if it is for one.
    #[serde(skip_serializing_if = "Option::is_none")]
    user_ref: Option<Text<UserRef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_uses: Option<u32>,
    used_by: Vec<Text<UserRef>>,
    creator: Text<UserRef>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    expires_at: Option<OffsetDateTime>,
    #[serde(
        with = "time::serde::rfc3339::option",
        skip_serializing_if = "Option::is_none"
    )]
    revoked_at: Option<OffsetDateTime>,
}

impl From<ServerInvite> for InviteView {
    fn from(invite: ServerInvite) -> Self {
        Self {
            invite_code: invite.code,
            user_ref: invite.user_ref.map(Text),
            max_uses: invite.max_uses,
            used_by: invite
                .uses
                .into_iter()
                .map(|invite_use| Text(invite_use.user_ref))
                .collect(),
            creator: Text(invite.creator),
            created_at: invite.created_at,
            expires_at: invite.expires_at,
            revoked_at: invite.revoked_at,
        }
    }
}

impl Tool for CreateInvite {
    const NAME: &'static str = "create_invite";
    const EFFECT: Effect = Effect::Create;
    type Output = InviteView;

    async fn run(self, session: &Session) -> Result<InviteView> {
        let invite = requests::invites::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            &NewServerInvite {
                user_ref: self.user_ref.map(|user_ref| user_ref.0),
                max_uses: self.max_uses,
                expires_at: self
                    .expires
                    .map(|Text(Expiry(expires_at))| expires_at.map(Timestamp)),
            },
        )
        .await?;
        Ok(invite.into())
    }
}

/// List a server's invites. Server admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListInvites {
    server_ref: Text<ServerRef>,
    /// Include those that were revoked or have no uses left.
    #[serde(default)]
    include_spent: bool,
}

impl Tool for ListInvites {
    const NAME: &'static str = "list_invites";
    const EFFECT: Effect = Effect::Read;
    type Output = Vec<InviteView>;

    async fn run(self, session: &Session) -> Result<Vec<InviteView>> {
        let invites = requests::invites::fetch_by_server(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            self.include_spent,
        )
        .await?;
        Ok(invites.into_iter().map(Into::into).collect())
    }
}

/// Change when an invite expires, even if it already did. Server admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateInvite {
    server_ref: Text<ServerRef>,
    invite_code: String,
    /// Days from now such as `7d`, an RFC 3339 time, or `never`.
    expires: Text<Expiry>,
}

impl Tool for UpdateInvite {
    const NAME: &'static str = "update_invite";
    const EFFECT: Effect = Effect::Replace;
    type Output = InviteView;

    async fn run(self, session: &Session) -> Result<InviteView> {
        let Text(Expiry(expires_at)) = self.expires;
        let invite = requests::invites::update(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            &self.invite_code,
            &ServerInviteUpdate { expires_at },
        )
        .await?;
        Ok(invite.into())
    }
}

/// Revoke an invite for good. Server admins only. Those who joined with it
/// stay.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RevokeInvite {
    server_ref: Text<ServerRef>,
    invite_code: String,
}

impl Tool for RevokeInvite {
    const NAME: &'static str = "revoke_invite";
    const EFFECT: Effect = Effect::Destroy;
    type Output = InviteView;

    async fn run(self, session: &Session) -> Result<InviteView> {
        let invite = requests::invites::revoke(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            &self.invite_code,
        )
        .await?;
        Ok(invite.into())
    }
}
