use runelink_client::requests;
use runelink_types::{Host, ServerBan, ServerBanTarget, ServerRef, UserRef};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::Done;
use crate::{Effect, Error, Result, Session, Tool, text::Text};

/// Remove a user, or everyone on a host, from a server and keep them from
/// joining again. Server admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct BanFromServer {
    server_ref: Text<ServerRef>,
    user_ref: Option<Text<UserRef>>,
    /// The host, instead of `user_ref`.
    all_on_host: Option<Text<Host>>,
}

fn target(
    user_ref: Option<Text<UserRef>>,
    all_on_host: Option<Text<Host>>,
) -> Result<ServerBanTarget> {
    match (user_ref, all_on_host) {
        (Some(Text(user_ref)), None) => Ok(ServerBanTarget {
            host: user_ref.host,
            user_name: Some(user_ref.name),
        }),
        (None, Some(Text(host))) => Ok(ServerBanTarget {
            host,
            user_name: None,
        }),
        _ => Err(Error::InvalidArguments(
            "expected either user_ref or all_on_host".into(),
        )),
    }
}

#[derive(Serialize)]
pub struct BanView {
    #[serde(skip_serializing_if = "Option::is_none")]
    user_ref: Option<Text<UserRef>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    all_on_host: Option<Host>,
    creator: Text<UserRef>,
    #[serde(with = "time::serde::rfc3339")]
    created_at: OffsetDateTime,
}

impl From<ServerBan> for BanView {
    fn from(ban: ServerBan) -> Self {
        let ServerBanTarget { host, user_name } = ban.target;
        let (user_ref, all_on_host) = match user_name {
            Some(name) => (Some(Text(UserRef::new(name, host))), None),
            None => (None, Some(host)),
        };
        Self {
            user_ref,
            all_on_host,
            creator: Text(ban.creator),
            created_at: ban.created_at,
        }
    }
}

impl Tool for BanFromServer {
    const NAME: &'static str = "ban_from_server";
    const EFFECT: Effect = Effect::Destroy;
    type Output = BanView;

    async fn run(self, session: &Session) -> Result<BanView> {
        let ban = requests::bans::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            &target(self.user_ref, self.all_on_host)?,
        )
        .await?;
        Ok(ban.into())
    }
}

/// List a server's bans. Server admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListServerBans {
    server_ref: Text<ServerRef>,
}

impl Tool for ListServerBans {
    const NAME: &'static str = "list_server_bans";
    const EFFECT: Effect = Effect::Read;
    type Output = Vec<BanView>;

    async fn run(self, session: &Session) -> Result<Vec<BanView>> {
        let bans = requests::bans::fetch_by_server(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
        )
        .await?;
        Ok(bans.into_iter().map(Into::into).collect())
    }
}

/// Undo a ban of a user or host. Server admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UnbanFromServer {
    server_ref: Text<ServerRef>,
    user_ref: Option<Text<UserRef>>,
    /// The host, instead of `user_ref`.
    all_on_host: Option<Text<Host>>,
}

impl Tool for UnbanFromServer {
    const NAME: &'static str = "unban_from_server";
    const EFFECT: Effect = Effect::Update;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::bans::delete(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            &target(self.user_ref, self.all_on_host)?,
        )
        .await?;
        Ok(Done { done: true })
    }
}
