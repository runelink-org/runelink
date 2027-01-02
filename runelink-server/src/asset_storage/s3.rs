use std::{
    fmt::{self, Display},
    path::Path,
    time::Duration,
};

use async_trait::async_trait;
use futures_util::FutureExt;
use reqwest::{
    Client, RequestBuilder, Response, StatusCode,
    header::{
        CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_LENGTH, CONTENT_TYPE,
    },
    redirect::Policy,
};
use runelink_types::{
    asset::{Asset, AssetId, AssetUrl},
    user::UserRef,
};
use rusty_s3::{Bucket, Credentials, S3Action, UrlStyle};
use serde::Deserialize;
use tokio::fs::File;
use url::Url;

use super::{
    AssetStorage, FILE_CACHE_CONTROL, SignedUrls, content_disposition,
    content_type, storage_error,
};
use crate::{
    asset_urls::{self, DOWNLOAD_URL_LIFETIME},
    error::{ApiError, ApiResult},
};

/// How long a request may take, not counting the time to send a file.
const TIMEOUT: Duration = Duration::from_secs(30);

/// How long the URLs of the host's own requests work for.
const REQUEST_URL_LIFETIME: Duration = Duration::from_secs(5 * 60);

/// The slowest that a file may be sent, in bytes per second.
const MIN_UPLOAD_SPEED: u64 = 100_000;

/// A bucket of an S3-compatible service.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct S3Config {
    endpoint: Url,
    bucket: String,
    region: String,
    access_key_id: String,
    secret_access_key: String,
}

impl fmt::Debug for S3Config {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Config")
            .field("endpoint", &self.endpoint.as_str())
            .field("bucket", &self.bucket)
            .finish_non_exhaustive()
    }
}

/// Stores files in a bucket of an S3-compatible service, which clients download
/// them from.
#[derive(Clone, Debug)]
pub struct S3Storage {
    bucket: Bucket,
    credentials: Credentials,
    client: Client,
}

impl S3Storage {
    pub fn new(
        config: &S3Config,
        is_host_secure: bool,
    ) -> Result<Self, String> {
        // Clients and other hosts refuse less secure URLs than the host's
        if is_host_secure && config.endpoint.scheme() != "https" {
            return Err("its endpoint must use HTTPS".into());
        }
        Ok(Self {
            // Every service supports paths, but not all have a subdomain for
            // each bucket
            bucket: Bucket::new(
                config.endpoint.clone(),
                UrlStyle::Path,
                config.bucket.clone(),
                config.region.clone(),
            )
            .map_err(|error| error.to_string())?,
            credentials: Credentials::new(
                config.access_key_id.clone(),
                config.secret_access_key.clone(),
            ),
            client: Client::builder()
                .redirect(Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .build()
                .map_err(|error| error.to_string())?,
        })
    }
}

#[async_trait]
impl AssetStorage for S3Storage {
    async fn store(&self, asset: &Asset, path: &Path) -> ApiResult<()> {
        let file = File::open(path).await.map_err(storage_error)?;
        let time_to_send = Duration::from_secs(asset.size / MIN_UPLOAD_SPEED);
        let url = self
            .bucket
            .put_object(Some(&self.credentials), &asset.id.to_string())
            .sign(REQUEST_URL_LIFETIME);
        let request = self
            .client
            .put(url)
            .timeout(TIMEOUT + time_to_send)
            .header(CONTENT_TYPE, &asset.content_type)
            .header(CONTENT_DISPOSITION, content_disposition(asset, true))
            .header(CACHE_CONTROL, FILE_CACHE_CONTROL)
            // Services need it, but streams have no known size
            .header(CONTENT_LENGTH, asset.size)
            .body(file);
        send(request)
            .await?
            .map(drop)
            .ok_or_else(|| storage_error("the bucket wasn't found"))
    }

    async fn size(&self, asset_id: AssetId) -> ApiResult<Option<u64>> {
        let url = self
            .bucket
            .head_object(Some(&self.credentials), &asset_id.to_string())
            .sign(REQUEST_URL_LIFETIME);
        let request = self.client.head(url).timeout(TIMEOUT);
        let Some(response) = send(request).await? else {
            return Ok(None);
        };
        response
            .headers()
            .get(CONTENT_LENGTH)
            .and_then(|size| size.to_str().ok()?.parse().ok())
            .map(Some)
            .ok_or_else(|| storage_error("a file's size is missing"))
    }

    async fn delete(&self, asset_id: AssetId) -> ApiResult<()> {
        let url = self
            .bucket
            .delete_object(Some(&self.credentials), &asset_id.to_string())
            .sign(REQUEST_URL_LIFETIME);
        let request = self.client.delete(url).timeout(TIMEOUT);
        send(request).await.map(drop)
    }

    /// Defers it, although it is fast, so that messages never wait for it.
    fn sign_urls(
        &self,
        assets: Vec<Asset>,
        _user: Option<&UserRef>,
        download: bool,
    ) -> SignedUrls {
        let storage = self.clone();
        let expires_at = asset_urls::expiry(DOWNLOAD_URL_LIFETIME);
        let sign = move |asset: Asset| {
            let key = asset.id.to_string();
            let mut request =
                storage.bucket.get_object(Some(&storage.credentials), &key);
            let query = request.query_mut();
            // Override the headers that the file was stored with
            query.insert(
                "response-content-type",
                content_type(&asset).to_owned(),
            );
            query.insert(
                "response-content-disposition",
                content_disposition(&asset, download),
            );
            AssetUrl {
                asset_id: asset.id,
                url: request.sign(DOWNLOAD_URL_LIFETIME).into(),
                expires_at,
            }
        };
        let urls = async { Ok(assets.into_iter().map(sign).collect()) };
        SignedUrls::Deferred(urls.boxed())
    }
}

/// Send a request, which has no response if the file isn't stored.
async fn send(request: RequestBuilder) -> ApiResult<Option<Response>> {
    // The URL is signed, so it must not be logged
    let failed = |error: reqwest::Error| {
        unavailable(format_args!("{:?}", error.without_url()))
    };
    let response = request.send().await.map_err(failed)?;
    let status = response.status();
    if status.is_success() {
        return Ok(Some(response));
    }
    // The rest may have the signature
    let body = response.text().await.map_err(failed)?;
    let code = body
        .split_once("<Code>")
        .and_then(|(_, rest)| rest.split_once("</Code>"))
        .map_or("", |(code, _)| code);
    // Others may be of the bucket. HEAD requests have no code.
    if status == StatusCode::NOT_FOUND && matches!(code, "" | "NoSuchKey") {
        return Ok(None);
    }
    let reason = format_args!("{status} {code:?}");
    let may_work_later = status.is_server_error()
        || matches!(
            status,
            StatusCode::TOO_MANY_REQUESTS | StatusCode::REQUEST_TIMEOUT
        );
    Err(if may_work_later {
        unavailable(reason)
    } else {
        storage_error(reason)
    })
}

/// The service failed for now, so the same request may work later.
fn unavailable(reason: impl Display) -> ApiError {
    ApiError::Unavailable(format!("Asset storage failed: {reason}"))
}
