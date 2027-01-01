use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

pub use crate::ids::{LoginId, LoginSessionId};

/// What API tokens start with, which tells them apart from access tokens and
/// lets secret scanners recognize them.
pub const API_TOKEN_PREFIX: &str = "rune_";

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "sqlx", derive(sqlx::Type))]
#[cfg_attr(
    feature = "sqlx",
    sqlx(type_name = "TEXT", rename_all = "snake_case")
)]
#[serde(rename_all = "snake_case")]
pub enum LoginKind {
    /// Starts a session for each client that logs in with it
    Password,
    /// A token that clients send in place of an access token, without a
    /// session
    ApiToken,
    /// Lets the manager of a linked account, another user of the same host,
    /// start sessions as it
    Manager,
    /// Starts a session each time that the user connects the app with OAuth
    App,
}

/// One of the ways that a user can log in to their home host. All of them give
/// the user's full access.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Login {
    pub id: LoginId,
    pub kind: LoginKind,
    /// Chosen by the user for API tokens, and by the app for apps
    pub name: Option<String>,
    /// The manager who can log in with it, who is always on the same host
    pub manager_name: Option<String>,
    /// The URL of the client ID metadata document that identifies an app
    pub client_id: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// Approximate, and not updated while a connection stays open
    #[serde(with = "time::serde::rfc3339::option")]
    pub last_used_at: Option<OffsetDateTime>,
    #[serde(with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
}

/// A client that is logged in.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LoginSession {
    pub id: LoginSessionId,
    /// The kind of login that started it
    pub login_kind: LoginKind,
    /// Chosen by the client, such as "Runelink CLI"
    pub name: Option<String>,
    #[serde(with = "time::serde::rfc3339")]
    pub created_at: OffsetDateTime,
    /// Approximate, and not updated while a connection stays open
    #[serde(with = "time::serde::rfc3339")]
    pub last_used_at: OffsetDateTime,
    /// Extended whenever the client refreshes its tokens
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
    /// Whether this is the session that asked
    pub current: bool,
}

/// A password for a user who has none yet.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewPassword {
    pub password: String,
}

impl std::fmt::Debug for NewPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewPassword")
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// A new user that the user who creates it manages.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewLinkedAccount {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
}

/// Starts a session as one of the user's linked accounts.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LinkedAccountLogin {
    pub name: String,
    pub client_id: Option<String>,
    /// Names the new session for the user
    pub session_name: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewApiToken {
    pub name: String,
    #[serde(default, with = "time::serde::rfc3339::option")]
    pub expires_at: Option<OffsetDateTime>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ApiTokenUpdate {
    pub name: String,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CreatedApiToken {
    pub login: Login,
    /// The host can't return it again.
    pub token: String,
}

impl std::fmt::Debug for CreatedApiToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedApiToken")
            .field("login", &self.login)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn created_api_token_debug_redacts_token() {
        let created = CreatedApiToken {
            login: Login {
                id: LoginId::new(),
                kind: LoginKind::ApiToken,
                name: Some("agent".into()),
                manager_name: None,
                client_id: None,
                created_at: OffsetDateTime::UNIX_EPOCH,
                last_used_at: None,
                expires_at: None,
            },
            token: "secret-token".into(),
        };
        assert!(!format!("{created:?}").contains("secret-token"));
    }
}
