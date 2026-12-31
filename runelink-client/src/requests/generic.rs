use std::fmt::Debug;

use log::debug;
use percent_encoding::{NON_ALPHANUMERIC, PercentEncode, utf8_percent_encode};
use reqwest::Client;
use runelink_types::{
    UserRef,
    capability::{Capability, HTTP_CAPABILITY_HEADER},
};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    capabilities::http_header_value,
    error::{Error, Result},
};

/// Escapes text for a URL's path, so that it stays a single segment, unless it
/// is `.` or `..`.
pub fn path_segment(text: &str) -> PercentEncode<'_> {
    utf8_percent_encode(text, NON_ALPHANUMERIC)
}

/// The path of a user beneath a list of users.
pub fn user_path(user_ref: &UserRef) -> String {
    format!("{}/{}", user_ref.host, path_segment(&user_ref.name))
}

pub async fn fetch_text(client: &Client, url: &str) -> Result<String> {
    debug!("fetching text: {url}");
    let response = client.get(url).send().await?;
    let status = response.status();
    if !status.is_success() {
        let message = response.text().await.unwrap_or_else(|e| {
            format!("Failed to get error message body: {e}")
        });
        return Err(Error::from_status(status, message));
    }
    let text_data = response.text().await?;
    Ok(text_data)
}

pub async fn fetch_json<T>(
    client: &Client,
    url: &str,
    capability: Capability,
) -> Result<T>
where
    T: DeserializeOwned,
{
    debug!("fetching json: {url}");
    let response = client
        .get(url)
        .header(HTTP_CAPABILITY_HEADER, http_header_value(&capability)?)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let message = response.text().await.unwrap_or_else(|e| {
            format!("Failed to get error message body: {e}")
        });
        return Err(Error::from_status(status, message));
    }
    let data = response.json::<T>().await?;
    Ok(data)
}

pub async fn post_json<I, O>(
    client: &Client,
    url: &str,
    request_body: &I,
    capability: Capability,
) -> Result<O>
where
    I: Debug + Serialize,
    O: DeserializeOwned,
{
    debug!("posting json: {url}\n{request_body:#?}");
    let response = client
        .post(url)
        .header(HTTP_CAPABILITY_HEADER, http_header_value(&capability)?)
        .json(request_body)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let message = response.text().await.unwrap_or_else(|e| {
            format!("Failed to get error message body: {e}")
        });
        return Err(Error::from_status(status, message));
    }
    let data = response.json::<O>().await?;
    Ok(data)
}

/// Helper to fetch text with client access token.
pub async fn fetch_text_authed(
    client: &Client,
    url: &str,
    access_token: &str,
) -> Result<String> {
    debug!("fetching text (authenticated): {url}");
    let response = client
        .get(url)
        .header("Authorization", format!("Bearer {access_token}"))
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let message = response.text().await.unwrap_or_else(|e| {
            format!("Failed to get error message body: {e}")
        });
        return Err(Error::from_status(status, message));
    }
    let text_data = response.text().await?;
    Ok(text_data)
}

/// Helper to fetch JSON with client access token.
pub async fn fetch_json_authed<T>(
    client: &Client,
    url: &str,
    access_token: &str,
    capability: Capability,
) -> Result<T>
where
    T: DeserializeOwned,
{
    debug!("fetching json (authenticated): {url}");
    let response = client
        .get(url)
        .header("Authorization", format!("Bearer {access_token}"))
        .header(HTTP_CAPABILITY_HEADER, http_header_value(&capability)?)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let message = response.text().await.unwrap_or_else(|e| {
            format!("Failed to get error message body: {e}")
        });
        return Err(Error::from_status(status, message));
    }
    let data = response.json::<T>().await?;
    Ok(data)
}

/// Helper to post JSON with client access token.
pub async fn post_json_authed<I, O>(
    client: &Client,
    url: &str,
    access_token: &str,
    request_body: &I,
    capability: Capability,
) -> Result<O>
where
    I: Debug + Serialize,
    O: DeserializeOwned,
{
    debug!("posting json (authenticated): {url}\n{request_body:#?}");
    let response = client
        .post(url)
        .header("Authorization", format!("Bearer {access_token}"))
        .header(HTTP_CAPABILITY_HEADER, http_header_value(&capability)?)
        .json(request_body)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let message = response.text().await.unwrap_or_else(|e| {
            format!("Failed to get error message body: {e}")
        });
        return Err(Error::from_status(status, message));
    }
    let data = response.json::<O>().await?;
    Ok(data)
}

/// Helper to delete with client access token.
pub async fn delete_authed(
    client: &Client,
    url: &str,
    access_token: &str,
    capability: Capability,
) -> Result<()> {
    debug!("deleting (authenticated): {url}");
    send_empty_authed(client.delete(url), access_token, capability).await
}

/// Helper to post without a body, and expect none back, with client access
/// token.
pub async fn post_empty_authed(
    client: &Client,
    url: &str,
    access_token: &str,
    capability: Capability,
) -> Result<()> {
    debug!("posting (authenticated): {url}");
    send_empty_authed(client.post(url), access_token, capability).await
}

/// Helper to put without a body, ignoring the reply, with client access token.
pub async fn put_empty_authed(
    client: &Client,
    url: &str,
    access_token: &str,
    capability: Capability,
) -> Result<()> {
    debug!("putting (authenticated): {url}");
    send_empty_authed(client.put(url), access_token, capability).await
}

async fn send_empty_authed(
    request: reqwest::RequestBuilder,
    access_token: &str,
    capability: Capability,
) -> Result<()> {
    let response = request
        .header("Authorization", format!("Bearer {access_token}"))
        .header(HTTP_CAPABILITY_HEADER, http_header_value(&capability)?)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let message = response.text().await.unwrap_or_else(|e| {
            format!("Failed to get error message body: {e}")
        });
        return Err(Error::from_status(status, message));
    }
    Ok(())
}

pub async fn patch_json_authed<I, O>(
    client: &Client,
    url: &str,
    access_token: &str,
    request_body: &I,
    capability: Capability,
) -> Result<O>
where
    I: Debug + Serialize,
    O: DeserializeOwned,
{
    debug!("patching json (authenticated): {url}\n{request_body:#?}");
    let response = client
        .patch(url)
        .header("Authorization", format!("Bearer {access_token}"))
        .header(HTTP_CAPABILITY_HEADER, http_header_value(&capability)?)
        .json(request_body)
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let message = response.text().await.unwrap_or_else(|e| {
            format!("Failed to get error message body: {e}")
        });
        return Err(Error::from_status(status, message));
    }
    let data = response.json::<O>().await?;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_stay_a_single_segment_of_the_path() {
        let host = "example.com".parse().expect("a valid host");
        let user_ref = UserRef::new("../../a/users?b#c%2F d+e".into(), host);
        assert_eq!(
            user_path(&user_ref),
            "example.com/%2E%2E%2F%2E%2E%2Fa%2Fusers%3Fb%23c%252F%20d%2Be"
        );
    }
}
