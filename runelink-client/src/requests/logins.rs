use log::info;
use reqwest::Client;
use runelink_types::{
    TokenResponse, User,
    capability::Capability,
    login::{
        ApiTokenUpdate, CreatedApiToken, LinkedAccountLogin, Login, LoginId,
        LoginSession, LoginSessionId, NewApiToken, NewLinkedAccount,
        NewPassword,
    },
};

use crate::error::Result;

use super::{
    delete_authed, fetch_json_authed, patch_json_authed, post_json_authed,
};

pub async fn fetch_all(
    client: &Client,
    api_url: &str,
    access_token: &str,
) -> Result<Vec<Login>> {
    let url = format!("{api_url}/logins");
    info!("fetching logins: {url}");
    fetch_json_authed(client, &url, access_token, Capability::LoginsRead).await
}

pub async fn create_api_token(
    client: &Client,
    api_url: &str,
    access_token: &str,
    new_token: &NewApiToken,
) -> Result<CreatedApiToken> {
    let url = format!("{api_url}/logins/api_tokens");
    info!("creating API token: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        new_token,
        Capability::LoginsWrite,
    )
    .await
}

pub async fn update_api_token(
    client: &Client,
    api_url: &str,
    access_token: &str,
    login_id: LoginId,
    update: &ApiTokenUpdate,
) -> Result<Login> {
    let url = format!("{api_url}/logins/api_tokens/{login_id}");
    info!("updating API token: {url}");
    patch_json_authed(
        client,
        &url,
        access_token,
        update,
        Capability::LoginsWrite,
    )
    .await
}

/// Create a password for a user who has none.
pub async fn create_password(
    client: &Client,
    api_url: &str,
    access_token: &str,
    new_password: &NewPassword,
) -> Result<Login> {
    let url = format!("{api_url}/logins/password");
    info!("creating password: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        new_password,
        Capability::LoginsWrite,
    )
    .await
}

/// Delete an API token, a connected app, or the password of a linked account.
pub async fn delete(
    client: &Client,
    api_url: &str,
    access_token: &str,
    login_id: LoginId,
) -> Result<()> {
    let url = format!("{api_url}/logins/{login_id}");
    info!("deleting login: {url}");
    delete_authed(client, &url, access_token, Capability::LoginsWrite).await
}

pub async fn fetch_sessions(
    client: &Client,
    api_url: &str,
    access_token: &str,
) -> Result<Vec<LoginSession>> {
    let url = format!("{api_url}/sessions");
    info!("fetching sessions: {url}");
    fetch_json_authed(client, &url, access_token, Capability::LoginsRead).await
}

/// End a session, which logs its client out.
pub async fn delete_session(
    client: &Client,
    api_url: &str,
    access_token: &str,
    session_id: LoginSessionId,
) -> Result<()> {
    let url = format!("{api_url}/sessions/{session_id}");
    info!("deleting session: {url}");
    delete_authed(client, &url, access_token, Capability::LoginsWrite).await
}

/// List the accounts that the user manages.
pub async fn fetch_linked_accounts(
    client: &Client,
    api_url: &str,
    access_token: &str,
) -> Result<Vec<User>> {
    let url = format!("{api_url}/linked_accounts");
    info!("fetching linked accounts: {url}");
    fetch_json_authed(client, &url, access_token, Capability::LoginsRead).await
}

pub async fn create_linked_account(
    client: &Client,
    api_url: &str,
    access_token: &str,
    new_account: &NewLinkedAccount,
) -> Result<User> {
    let url = format!("{api_url}/linked_accounts");
    info!("creating linked account: {url}");
    post_json_authed(
        client,
        &url,
        access_token,
        new_account,
        Capability::LoginsWrite,
    )
    .await
}

/// Start a session as one of the user's linked accounts.
pub async fn log_in_linked_account(
    client: &Client,
    api_url: &str,
    access_token: &str,
    login: &LinkedAccountLogin,
) -> Result<TokenResponse> {
    let url = format!("{api_url}/linked_accounts/sessions");
    info!("logging in to linked account: {url}");
    post_json_authed(client, &url, access_token, login, Capability::LoginsWrite)
        .await
}
