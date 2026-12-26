use runelink_types::UserRef;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

use crate::error::CliError;
use crate::storage::{get_data_file_path, load_data, update_data};

const AUTH_CACHE_FILENAME: &str = "auth.json";

/// Cached authentication data for a single account.
#[derive(Serialize, Deserialize, Debug, Clone, PartialEq)]
pub struct AccountAuth {
    /// Long-lived refresh token, unless logged in with an API token
    pub refresh_token: Option<String>,
    /// Optional cached access token, or the API token
    pub access_token: Option<String>,
    /// Optional expiration timestamp (Unix timestamp)
    pub expires_at: Option<i64>,
    /// Optional client ID used for token requests
    pub client_id: Option<String>,
    /// Optional scope used for token requests
    pub scope: Option<String>,
}

/// Auth cache storing authentication data for multiple accounts.
/// Keys are "name@host" identity strings (JSON requires string keys).
#[derive(Serialize, Deserialize, Debug, Default, Clone, PartialEq)]
pub struct AuthCache {
    pub accounts: HashMap<String, AccountAuth>,
}

impl AuthCache {
    /// Load auth cache from disk.
    pub fn load() -> Result<Self, CliError> {
        load_data(&get_data_file_path(AUTH_CACHE_FILENAME)?)
    }

    /// Reloads the auth cache, applies `change`, and saves it if that changed
    /// it.
    pub fn update(
        &mut self,
        change: impl FnOnce(&mut Self),
    ) -> Result<(), CliError> {
        *self = update_data(&get_data_file_path(AUTH_CACHE_FILENAME)?, change)?;
        Ok(())
    }

    /// Get auth data for a user.
    pub fn get(&self, user_ref: &UserRef) -> Option<&AccountAuth> {
        self.accounts.get(&user_ref.as_subject())
    }

    /// Set auth data for a user.
    pub fn set(&mut self, user_ref: &UserRef, auth: AccountAuth) {
        self.accounts.insert(user_ref.as_subject(), auth);
    }

    /// Remove auth data for a user.
    pub fn remove(&mut self, user_ref: &UserRef) -> Option<AccountAuth> {
        self.accounts.remove(&user_ref.as_subject())
    }

    /// Check if a user has auth data.
    #[allow(dead_code)]
    pub fn has_auth(&self, user_ref: &UserRef) -> bool {
        self.accounts.contains_key(&user_ref.as_subject())
    }
}
