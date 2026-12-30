use runelink_client::requests;
use runelink_types::{
    DmChannelRef, Host, ServerRef,
    channel::TextChannelOwnerRef,
    profile::{self, FullProfile, NewProfile, ProfileRef, ProfileUpdate},
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{members::Member, text_patch};
use crate::{Effect, Error, Result, Session, Tool, text::Text};

#[derive(Serialize)]
pub struct ProfileView {
    profile_ref: Text<ProfileRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    display_name: Option<String>,
    /// Only looked up for a profile on its own.
    #[serde(skip_serializing_if = "Option::is_none")]
    bio: Option<String>,
}

impl ProfileView {
    pub fn new(host: &Host, profile: profile::Profile) -> Self {
        Self {
            profile_ref: Text(ProfileRef::new(host.clone(), profile.id)),
            display_name: profile.display_name,
            bio: None,
        }
    }

    fn full(host: &Host, full: FullProfile) -> Self {
        Self {
            bio: full.bio,
            ..Self::new(host, full.profile)
        }
    }
}

/// Change how a server shows you in place of your own profile, which fills in
/// what you don't set. What you leave out stays as it is, and empty text
/// removes it.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateServerProfile {
    server_ref: Text<ServerRef>,
    display_name: Option<String>,
    /// Plain text about yourself, up to 500 characters.
    bio: Option<String>,
}

impl Tool for UpdateServerProfile {
    const NAME: &'static str = "update_server_profile";
    const EFFECT: Effect = Effect::Destroy;
    type Output = Member;

    async fn run(self, session: &Session) -> Result<Member> {
        let membership = requests::memberships::update_profile(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.server_ref.0,
            &session.user_ref,
            &ProfileUpdate {
                display_name: text_patch(self.display_name),
                bio: text_patch(self.bio),
            },
        )
        .await?;
        Ok(Member::new(&self.server_ref.0.host, membership.into()))
    }
}

/// Create a profile to send messages in a server or group DM with, such as for
/// the author of what they are copied from. Its admins only. One that no
/// message uses is deleted from an hour after its last change.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateMessageProfile {
    /// Either this or `dm_channel_ref` is needed.
    server_ref: Option<Text<ServerRef>>,
    dm_channel_ref: Option<Text<DmChannelRef>>,
    /// Up to 256 characters.
    display_name: String,
    /// Plain text about them, up to 500 characters.
    bio: Option<String>,
}

impl Tool for CreateMessageProfile {
    const NAME: &'static str = "create_message_profile";
    const EFFECT: Effect = Effect::Create;
    type Output = ProfileView;

    async fn run(self, session: &Session) -> Result<ProfileView> {
        let owner_ref: TextChannelOwnerRef =
            match (self.server_ref, self.dm_channel_ref) {
                (Some(Text(server_ref)), None) => server_ref.into(),
                (None, Some(Text(dm_channel_ref))) => dm_channel_ref.into(),
                _ => {
                    return Err(Error::InvalidArguments(
                        "either server_ref or dm_channel_ref must be set"
                            .into(),
                    ));
                }
            };
        let profile = requests::profiles::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &owner_ref,
            &NewProfile {
                display_name: self.display_name,
                bio: self.bio,
            },
        )
        .await?;
        Ok(ProfileView::full(&owner_ref.host, profile))
    }
}

/// Get a server or message profile with its bio.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetProfile {
    profile_ref: Text<ProfileRef>,
}

impl Tool for GetProfile {
    const NAME: &'static str = "get_profile";
    const EFFECT: Effect = Effect::Read;
    type Output = ProfileView;

    async fn run(self, session: &Session) -> Result<ProfileView> {
        let profile = requests::profiles::fetch_by_ref(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.profile_ref.0,
        )
        .await?;
        Ok(ProfileView::full(&self.profile_ref.0.host, profile))
    }
}

/// Change a message profile, and so every message sent with it. Admins of its
/// server or group DM only. What you leave out stays as it is.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateMessageProfile {
    profile_ref: Text<ProfileRef>,
    display_name: Option<String>,
    /// Empty to remove it.
    bio: Option<String>,
}

impl Tool for UpdateMessageProfile {
    const NAME: &'static str = "update_message_profile";
    const EFFECT: Effect = Effect::Destroy;
    type Output = ProfileView;

    async fn run(self, session: &Session) -> Result<ProfileView> {
        let profile = requests::profiles::update(
            &session.client,
            &session.api_url,
            &session.access_token,
            &self.profile_ref.0,
            &ProfileUpdate {
                display_name: self.display_name.map(Some),
                bio: text_patch(self.bio),
            },
        )
        .await?;
        Ok(ProfileView::full(&self.profile_ref.0.host, profile))
    }
}
