use log::info;
use reqwest::Client;
use runelink_types::{
    capability::Capability,
    user::{NewUser, User, UserRef, UserUpdate},
};

use crate::error::Result;

use super::{
    delete_authed, fetch_json, fetch_json_authed, patch_json_authed,
    post_json_authed,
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

pub async fn fetch_by_ref(
    client: &Client,
    api_url: &str,
    user_ref: UserRef,
) -> Result<User> {
    let url = format!(
        "{api_url}/users/{host}/{name}",
        host = user_ref.host,
        name = user_ref.name
    );
    info!("fetching user: {url}");
    fetch_json::<User>(client, &url, Capability::UsersRead).await
}

pub async fn update(
    client: &Client,
    api_url: &str,
    access_token: &str,
    user_ref: &UserRef,
    update: &UserUpdate,
) -> Result<User> {
    let url = format!("{api_url}/users/{}/{}", user_ref.host, user_ref.name);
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
    let url = format!(
        "{api_url}/users/{host}/{name}",
        host = user_ref.host,
        name = user_ref.name
    );
    info!("deleting user: {url}");
    delete_authed(client, &url, access_token, Capability::UsersDelete).await
}
