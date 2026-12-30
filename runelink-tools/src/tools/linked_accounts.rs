use runelink_client::requests;
use runelink_types::NewLinkedAccount;
use schemars::JsonSchema;
use serde::Deserialize;

use super::UserView;
use crate::{Effect, Result, Session, Tool};

/// List your linked accounts, which you can log in to without a password.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListLinkedAccounts {}

impl Tool for ListLinkedAccounts {
    const NAME: &'static str = "list_linked_accounts";
    const EFFECT: Effect = Effect::Read;
    type Output = Vec<UserView>;

    async fn run(self, session: &Session) -> Result<Vec<UserView>> {
        let users = requests::logins::fetch_linked_accounts(
            &session.client,
            &session.api_url,
            &session.access_token,
        )
        .await?;
        Ok(users.into_iter().map(Into::into).collect())
    }
}

/// Create an account that is linked to yours, such as for an agent.
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CreateLinkedAccount {
    /// Without a host.
    name: String,
    display_name: Option<String>,
}

impl Tool for CreateLinkedAccount {
    const NAME: &'static str = "create_linked_account";
    const EFFECT: Effect = Effect::Create;
    type Output = UserView;

    async fn run(self, session: &Session) -> Result<UserView> {
        let user = requests::logins::create_linked_account(
            &session.client,
            &session.api_url,
            &session.access_token,
            &NewLinkedAccount {
                name: self.name,
                display_name: self.display_name,
            },
        )
        .await?;
        Ok(user.into())
    }
}
