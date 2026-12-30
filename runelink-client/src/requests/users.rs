use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    user::{NewUser, User, UserProfile, UserRef, UserUpdate},
};

use crate::error::Result;

use super::{
    delete_authed, fetch_json, fetch_json_authed, patch_json_authed,
    post_json_authed, user_path,
};

pub async fn create(
    client: &Client,
    api_url: &str,
    access_token: &str,
    new_user: &NewUser,
) -> Result<User> {
    let url = format!("{api_url}/users");
    info!("creating user: {url}");
    post_json_authed::<NewUser, User>(
        client,
        &url,
        access_token,
        new_user,
        Capability::UsersCreate,
    )
    .await
}

pub async fn fetch_all(
    client: &Client,
    api_url: &str,
    access_token: &str,
) -> Result<Vec<User>> {
    let url = format!("{api_url}/users");
    info!("fetching all users: {url}");
    fetch_json_authed::<Vec<User>>(
        client,
        &url,
        access_token,
        Capability::UsersRead,
    )
    .await
}

/// Fetch a user. Hosts that are limited to some users need an access token.
pub async fn fetch_by_ref(
    client: &Client,
    api_url: &str,
    access_token: Option<&str>,
    user_ref: UserRef,
) -> Result<UserProfile> {
    let url = format!("{api_url}/users/{}", user_path(&user_ref));
    info!("fetching user: {url}");
    let capability = Capability::UsersRead;
    match access_token {
        Some(token) => fetch_json_authed(client, &url, token, capability).await,
        None => fetch_json(client, &url, capability).await,
    }
}

pub async fn update(
    client: &Client,
    api_url: &str,
    access_token: &str,
    user_ref: &UserRef,
    update: &UserUpdate,
) -> Result<UserProfile> {
    let url = format!("{api_url}/users/{}", user_path(user_ref));
    info!("updating user: {url}");
    patch_json_authed(
        client,
        &url,
        access_token,
        update,
        Capability::UsersUpdate,
    )
    .await
}

pub async fn delete(
    client: &Client,
    api_url: &str,
    access_token: &str,
    user_ref: UserRef,
) -> Result<()> {
    let url = format!("{api_url}/users/{}", user_path(&user_ref));
    info!("deleting user: {url}");
    delete_authed(client, &url, access_token, Capability::UsersDelete).await
}
