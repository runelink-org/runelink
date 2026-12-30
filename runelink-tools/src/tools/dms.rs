use futures_util::{StreamExt, stream};
use runelink_client::requests;
use runelink_types::{
    DmChannel, DmChannelContent, DmChannelKind, DmChannelMembershipUpdate,
    DmChannelRef, DmChannelRole, DmChannelUpdate, Host, NewDmChannel,
    NewDmChannelMembership, TextChannelRef, UserRef,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use super::{Done, MAX_CONCURRENT_REQUESTS, UserView, text_patch};
use crate::{Effect, Result, Session, Tool, text::Text};

/// List your direct message (DM) channels, with one user or a group.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListDms {}

#[derive(Serialize)]
pub struct Dm {
    pub dm_channel_ref: Text<DmChannelRef>,
    pub text_channel_ref: Text<TextChannelRef>,
    pub kind: DmChannelKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Left out for a group whose host can't be reached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub other_users: Option<Vec<UserView>>,
    /// Those of a group, which you can be one of.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub admins: Vec<Text<UserRef>>,
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

impl Dm {
    pub async fn fetch(session: &Session, dm_channel: DmChannel) -> Self {
        let (other_users, admins) = fetch_users(session, &dm_channel).await;
        Self {
            dm_channel_ref: Text(dm_channel.to_ref()),
            text_channel_ref: Text(dm_channel.text_channel_ref()),
            kind: dm_channel.kind(),
            title: dm_channel.title().map(Into::into),
            other_users,
            admins,
            updated_at: dm_channel.updated_at,
        }
    }
}

/// The other users and the admins.
async fn fetch_users(
    session: &Session,
    dm_channel: &DmChannel,
) -> (Option<Vec<UserView>>, Vec<Text<UserRef>>) {
    let Session {
        client,
        api_url,
        access_token,
        user_ref: own_ref,
        ..
    } = session;
    match &dm_channel.content {
        DmChannelContent::OneToOne { user_refs } => {
            let Some(user_ref) = user_refs.iter().find(|user| *user != own_ref)
            else {
                return (None, Vec::new());
            };
            let user = requests::users::fetch_by_ref(
                client,
                api_url,
                Some(access_token),
                user_ref.clone(),
            )
            .await;
            let user = user.map_or_else(
                |_| UserView {
                    user_ref: Text(user_ref.clone()),
                    display_name: None,
                },
                |profile| profile.user.into(),
            );
            (Some(vec![user]), Vec::new())
        }
        DmChannelContent::Group { .. } => {
            let Ok(members) = requests::dm_channels::fetch_members(
                client,
                api_url,
                access_token,
                &dm_channel.to_ref(),
            )
            .await
            else {
                return (None, Vec::new());
            };
            let admins = members
                .iter()
                .filter(|member| member.role == DmChannelRole::Admin)
                .map(|member| Text(member.user.as_ref()))
                .collect();
            let others = members
                .into_iter()
                .map(|member| UserView::from(member.user))
                .filter(|user| user.user_ref.0 != *own_ref)
                .collect();
            (Some(others), admins)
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

/// Get your DM channel with a user, opening one if there is none.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenDm {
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
                create_dm(session, NewDmChannel::OneToOne { user_ref }, None)
                    .await?
            }
        };
        Ok(Dm::fetch(session, dm_channel).await)
    }
}

/// Create a group DM, with you as its admin.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateGroupDm {
    /// The other users.
    user_refs: Vec<Text<UserRef>>,
    title: Option<String>,
    /// Yours by default.
    host: Option<Text<Host>>,
}

impl Tool for CreateGroupDm {
    const NAME: &'static str = "create_group_dm";
    const EFFECT: Effect = Effect::Create;
    type Output = Dm;

    async fn run(self, session: &Session) -> Result<Dm> {
        let new_dm_channel = NewDmChannel::Group {
            title: self.title.filter(|text| !text.is_empty()),
            user_refs: self.user_refs.into_iter().map(|user| user.0).collect(),
        };
        let host = self.host.as_ref().map(|host| &host.0);
        let dm_channel = create_dm(session, new_dm_channel, host).await?;
        Ok(Dm::fetch(session, dm_channel).await)
    }
}

/// Set the title of a group DM. Group admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateGroupDm {
    dm_channel_ref: Text<DmChannelRef>,
    /// From `list_dms`.
    #[serde(with = "time::serde::rfc3339")]
    #[schemars(with = "String")]
    updated_at: OffsetDateTime,
    /// Empty to remove it.
    title: String,
}

impl Tool for UpdateGroupDm {
    const NAME: &'static str = "update_group_dm";
    const EFFECT: Effect = Effect::Destroy;
    type Output = Dm;

    async fn run(self, session: &Session) -> Result<Dm> {
        let dm_channel = requests::dm_channels::update(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.dm_channel_ref.0,
            &DmChannelUpdate {
                expected_updated_at: self.updated_at,
                title: text_patch(Some(self.title)),
            },
        )
        .await?;
        Ok(Dm::fetch(session, dm_channel).await)
    }
}

/// Add a user to a group DM, which any member can.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AddDmMember {
    dm_channel_ref: Text<DmChannelRef>,
    user_ref: Text<UserRef>,
}

impl Tool for AddDmMember {
    const NAME: &'static str = "add_dm_member";
    const EFFECT: Effect = Effect::Update;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::dm_channels::create_membership(
            &session.client,
            &session.api_url,
            &session.access_token,
            &NewDmChannelMembership {
                dm_channel_ref: self.dm_channel_ref.0,
                user_ref: self.user_ref.0,
                role: DmChannelRole::Member,
            },
        )
        .await?;
        Ok(Done { done: true })
    }
}

/// Change a group DM member's role. Group admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SetDmMemberRole {
    dm_channel_ref: Text<DmChannelRef>,
    user_ref: Text<UserRef>,
    #[schemars(with = "String", extend("enum" = ["member", "admin"]))]
    role: DmChannelRole,
}

impl Tool for SetDmMemberRole {
    const NAME: &'static str = "set_dm_member_role";
    const EFFECT: Effect = Effect::Destroy;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::dm_channels::update_membership(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.dm_channel_ref.0,
            &self.user_ref.0,
            &DmChannelMembershipUpdate { role: self.role },
        )
        .await?;
        Ok(Done { done: true })
    }
}

/// Remove a member from a group DM, or yourself to leave. Group admins only,
/// except to leave.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RemoveDmMember {
    dm_channel_ref: Text<DmChannelRef>,
    user_ref: Text<UserRef>,
}

impl Tool for RemoveDmMember {
    const NAME: &'static str = "remove_dm_member";
    const EFFECT: Effect = Effect::Destroy;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::dm_channels::delete_membership(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.dm_channel_ref.0,
            &self.user_ref.0,
        )
        .await?;
        Ok(Done { done: true })
    }
}

async fn create_dm(
    session: &Session,
    new_dm_channel: NewDmChannel,
    host: Option<&Host>,
) -> Result<DmChannel> {
    Ok(requests::dm_channels::create(
        &session.client,
        &session.api_url,
        &session.access_token,
        &new_dm_channel,
        host,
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
