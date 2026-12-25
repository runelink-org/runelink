use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    login::{
        CreatedApiToken, Login, LoginId, LoginSession, LoginSessionId,
        NewApiToken,
    },
};

use crate::error::Result;

use super::{delete_authed, fetch_json_authed, post_json_authed};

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

/// Revoke an API token.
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
