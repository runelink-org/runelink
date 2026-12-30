use runelink_client::requests;
use runelink_types::{
    NewUser, User, UserRef, UserRole, UserUpdate, user::UserProfile,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::{Done, UserView, text_patch};
use crate::{Effect, Result, Session, Tool, text::Text};

/// Get a user, by default yourself.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetUser {
    user_ref: Option<Text<UserRef>>,
}

#[derive(Serialize)]
pub struct HostUser {
    #[serde(flatten)]
    user: UserView,
    is_host_admin: bool,
    /// Only looked up for a user on their own.
    #[serde(skip_serializing_if = "Option::is_none")]
    bio: Option<String>,
}

impl From<User> for HostUser {
    fn from(user: User) -> Self {
        Self {
            is_host_admin: user.is_admin(),
            user: user.into(),
            bio: None,
        }
    }
}

impl From<UserProfile> for HostUser {
    fn from(profile: UserProfile) -> Self {
        Self {
            bio: profile.bio,
            ..profile.user.into()
        }
    }
}

impl Tool for GetUser {
    const NAME: &'static str = "get_user";
    const EFFECT: Effect = Effect::Read;
    type Output = HostUser;

    async fn run(self, session: &Session) -> Result<HostUser> {
        let user = requests::users::fetch_by_ref(
            &session.client,
            &session.api_url,
            Some(&session.access_token),
            self.user_ref.map_or_else(
                || session.user_ref.clone(),
                |user_ref| user_ref.0,
            ),
        )
        .await?;
        Ok(user.into())
    }
}

/// List every user your host knows, on any host. Host admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListUsers {}

impl Tool for ListUsers {
    const NAME: &'static str = "list_users";
    const EFFECT: Effect = Effect::Read;
    type Output = Vec<HostUser>;

    async fn run(self, session: &Session) -> Result<Vec<HostUser>> {
        let users = requests::users::fetch_all(
            &session.client,
            &session.api_url,
            &session.access_token,
        )
        .await?;
        Ok(users.into_iter().map(Into::into).collect())
    }
}

/// Change your profile, which anyone can see. What you leave out stays as it
/// is, and empty text removes it.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateUser {
    display_name: Option<String>,
    /// Plain text about yourself, up to 500 characters.
    bio: Option<String>,
}

impl Tool for UpdateUser {
    const NAME: &'static str = "update_user";
    const EFFECT: Effect = Effect::Destroy;
    type Output = HostUser;

    async fn run(self, session: &Session) -> Result<HostUser> {
        let user = requests::users::update(
            &session.client,
            &session.api_url,
            &session.access_token,
            &session.user_ref,
            &UserUpdate {
                display_name: text_patch(self.display_name),
                bio: text_patch(self.bio),
            },
        )
        .await?;
        Ok(user.into())
    }
}

/// Create a user on your host without a way to log in, unlike `sign_up` and
/// `create_linked_account`. Host admins only.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateUser {
    /// Without a host.
    name: String,
    display_name: Option<String>,
    #[serde(default)]
    is_host_admin: bool,
}

impl Tool for CreateUser {
    const NAME: &'static str = "create_user";
    const EFFECT: Effect = Effect::Create;
    type Output = HostUser;

    async fn run(self, session: &Session) -> Result<HostUser> {
        let user = requests::users::create(
            &session.client,
            &session.api_url,
            &session.access_token,
            &NewUser {
                name: self.name,
                host: session.user_ref.host.clone(),
                display_name: self.display_name,
                role: match self.is_host_admin {
                    true => UserRole::Admin,
                    false => UserRole::User,
                },
            },
        )
        .await?;
        Ok(user.into())
    }
}

/// Delete a user for good: yourself, or as a host admin, any on your host.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct DeleteUser {
    user_ref: Text<UserRef>,
}

impl Tool for DeleteUser {
    const NAME: &'static str = "delete_user";
    const EFFECT: Effect = Effect::Destroy;
    type Output = Done;

    async fn run(self, session: &Session) -> Result<Done> {
        requests::users::delete(
            &session.client,
            &session.api_url,
            &session.access_token,
            self.user_ref.0,
        )
        .await?;
        Ok(Done { done: true })
    }
}
