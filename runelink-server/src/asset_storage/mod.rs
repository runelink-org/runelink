//! Where the files of assets are stored, which the config of a host chooses.
//!
//! To add a storage, implement [`AssetStorage`] in a module here and add it to
//! [`StorageConfig`], where the lowercase name of its variant is the `type` in
//! the config. Its settings must not show secrets in their [`Debug`] output,
//! which hosts log. Nothing else depends on which storage a host uses.
//!
//! A storage that keeps files on the disk needs its own directory. The host
//! receives uploads in [`HostConfig::asset_dir`], and when it starts, it moves
//! files from there that it stored before its config had another storage.

use std::{
    fmt::{Debug, Display},
    io,
    path::Path,
    sync::Arc,
};

use async_trait::async_trait;
use axum::{extract::Request, response::Response};
use futures_util::{StreamExt, future::BoxFuture, stream};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use runelink_types::{
    asset::{Asset, AssetId, AssetUrl, AssetUrls},
    user::UserRef,
};
use serde::Deserialize;
use tokio::fs;

use crate::{
    asset_urls::HostUrls,
    config::HostConfig,
    error::{ApiError, ApiResult},
    queries,
    state::AppState,
};

mod disk;
mod s3;

/// How many files are moved or deleted at once.
pub const MAX_CONCURRENT_FILES: usize = 8;

/// How long clients keep files.
const FILE_CACHE_CONTROL: &str = "private, max-age=3600";

/// Stores the file of each asset, which never changes once its upload is
/// complete. Clients upload files to the host, which stores them here, and
/// download them with the URLs that this signs.
///
/// The host never stores or deletes the same file at the same time, and lets
/// `store` and `delete` finish even if the client disconnects.
#[async_trait]
pub trait AssetStorage: Debug + Send + Sync {
    /// Store the file at `path` for an asset, replacing any earlier one. This
    /// may move it from there. Otherwise, it is deleted afterwards. Once this
    /// returns, the file must survive a crash, and `size` must find it.
    async fn store(&self, asset: &Asset, path: &Path) -> ApiResult<()>;

    /// The size of an asset's file, or `None` if it isn't stored.
    async fn size(&self, asset_id: AssetId) -> ApiResult<Option<u64>>;

    /// Delete the file of an asset, if it is stored.
    async fn delete(&self, asset_id: AssetId) -> ApiResult<()>;

    /// Sign a URL for each asset, which anyone who has it can get the file with
    /// for a day. If the host is secure, they must use HTTPS.
    ///
    /// Responses must have the asset's [`content_type`] and
    /// [`content_disposition`], so that browsers never show a file as a page
    /// that can run scripts. URLs last for
    /// [`DOWNLOAD_URL_LIFETIME`](crate::asset_urls::DOWNLOAD_URL_LIFETIME).
    /// They can name the `user` they are for, so that their use can be traced,
    /// unless they are for several users.
    fn sign_urls(
        &self,
        assets: Vec<Asset>,
        user: Option<&UserRef>,
        download: bool,
    ) -> SignedUrls;

    /// Respond to the download of a file with one of the host's own URLs, from
    /// [`HostUrls`]. Storages that sign other URLs don't need this.
    async fn serve(
        &self,
        _asset: &Asset,
        _request: Request,
    ) -> ApiResult<Response> {
        Err(ApiError::NotFound)
    }
}

/// Signed URLs, which are `Ready` if signing is fast, or `Deferred` if callers
/// shouldn't have to wait for it.
pub enum SignedUrls {
    Ready(ApiResult<Vec<AssetUrl>>),
    Deferred(BoxFuture<'static, ApiResult<Vec<AssetUrl>>>),
}

impl SignedUrls {
    pub async fn wait(self) -> ApiResult<Vec<AssetUrl>> {
        match self {
            Self::Ready(urls) => urls,
            Self::Deferred(urls) => urls.await,
        }
    }
}

/// Signed URLs, or none if signing failed. Clients can still ask for them.
pub fn urls_or_none(urls: ApiResult<Vec<AssetUrl>>) -> AssetUrls {
    let asset_urls = urls.unwrap_or_else(|error| {
        log::error!("Couldn't get the URLs of attachments: {error}");
        Vec::new()
    });
    AssetUrls {
        asset_urls,
        ..Default::default()
    }
}

/// Which storage a host uses, with its settings.
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
pub enum StorageConfig {
    /// The host's asset directory. The braces make it refuse unknown settings.
    Disk {},
    S3(s3::S3Config),
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self::Disk {}
    }
}

impl StorageConfig {
    pub fn open(
        &self,
        host: &HostConfig,
        urls: HostUrls,
    ) -> Result<Arc<dyn AssetStorage>, String> {
        Ok(match self {
            Self::Disk {} => {
                Arc::new(disk::DiskStorage::new(host.asset_dir.clone(), urls))
            }
            Self::S3(config) => {
                Arc::new(s3::S3Storage::new(config, host.secure)?)
            }
        })
    }
}

/// Move the files that the host stored in its asset directory, before its
/// config had another storage, to that one. Those that can't be moved are left
/// for the next start.
pub async fn move_from_disk(state: &AppState) -> ApiResult<()> {
    if matches!(state.config.asset_storage, StorageConfig::Disk {}) {
        return Ok(());
    }
    let dir = &state.config.asset_dir;
    let mut asset_ids: Vec<AssetId> = Vec::new();
    let mut files = fs::read_dir(dir).await.map_err(storage_error)?;
    while let Some(file) = files.next_entry().await.map_err(storage_error)? {
        // Others are of uploads
        if let Some(id) = file.file_name().to_str().and_then(|n| n.parse().ok())
        {
            asset_ids.push(id);
        }
    }
    if asset_ids.is_empty() {
        return Ok(());
    }
    log::info!("Moving {} files to the asset storage", asset_ids.len());
    stream::iter(asset_ids)
        .for_each_concurrent(MAX_CONCURRENT_FILES, async |id| {
            match move_file(state, id, &dir.join(id.to_string())).await {
                // Cleanups delete the files of deleted assets
                Ok(()) | Err(ApiError::NotFound) => {}
                Err(error) => {
                    log::error!("Failed to move the file of {id}: {error}");
                }
            }
        })
        .await;
    log::info!("Finished moving files to the asset storage");
    Ok(())
}

async fn move_file(
    state: &AppState,
    asset_id: AssetId,
    path: &Path,
) -> ApiResult<()> {
    let storage = &state.asset_storage;
    let asset = queries::assets::get_by_id(&*state.db_pool, asset_id)
        .await?
        .asset;
    let size = Some(asset.size);
    // Unless it is there already, since a later upload may have replaced it
    if storage.size(asset_id).await? != size {
        let metadata = fs::metadata(path).await.map_err(storage_error)?;
        if Some(metadata.len()) != size {
            return Err(ApiError::Internal("its size is wrong".into()));
        }
        storage.store(&asset, path).await?;
        if storage.size(asset_id).await? != size {
            return Err(ApiError::Internal("it wasn't stored".into()));
        }
    }
    remove_file(path).await
}

/// Delete a local file, if it exists.
pub async fn remove_file(path: &Path) -> ApiResult<()> {
    match fs::remove_file(path).await {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(storage_error(error))
        }
        _ => Ok(()),
    }
}

/// The content types of files that browsers may show, which can't run scripts.
/// Uploaders choose the content type, so it must be exactly one of these. For
/// example, browsers take "image/png;,text/html" for a page. Nothing else stops
/// scripts in files from a bucket.
const SHOWN_TYPES: &[&str] = &[
    "application/pdf",
    "audio/aac",
    "audio/flac",
    "audio/m4a",
    "audio/mp4",
    "audio/mpeg",
    "audio/ogg",
    "audio/wav",
    "audio/webm",
    "audio/x-m4a",
    "audio/x-wav",
    "image/avif",
    "image/bmp",
    "image/gif",
    "image/jpeg",
    "image/png",
    "image/webp",
    "text/plain",
    "video/mp4",
    "video/ogg",
    "video/quicktime",
    "video/webm",
];

/// The content type to send a file with. Browsers don't take text for UTF-8
/// otherwise.
fn content_type(asset: &Asset) -> &str {
    match asset.content_type.as_str() {
        "text/plain" => "text/plain; charset=utf-8",
        content_type => content_type,
    }
}

/// Makes browsers save a file under its name, if it is a `download` or could be
/// unsafe to show, and show it otherwise.
fn content_disposition(asset: &Asset, download: bool) -> String {
    let is_shown =
        !download && SHOWN_TYPES.contains(&asset.content_type.as_str());
    let kind = if is_shown { "inline" } else { "attachment" };
    let file_name = utf8_percent_encode(&asset.name, NON_ALPHANUMERIC);
    format!("{kind}; filename*=UTF-8''{file_name}")
}

/// Logs why storing, reading, or deleting a file failed, without telling clients.
pub fn storage_error(reason: impl Display) -> ApiError {
    log::error!("Asset storage failed: {reason}");
    ApiError::Internal("Asset storage failed".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browsers_only_show_files_that_cannot_run_scripts() {
        let disposition = |content_type: &str, download| {
            let asset = Asset {
                id: AssetId::new(),
                name: "a b".into(),
                content_type: content_type.into(),
                size: 1,
            };
            content_disposition(&asset, download)
        };
        let shown = "inline; filename*=UTF-8''a%20b";
        let saved = "attachment; filename*=UTF-8''a%20b";
        for content_type in ["image/png", "application/pdf"] {
            assert_eq!(disposition(content_type, false), shown);
            assert_eq!(disposition(content_type, true), saved);
        }
        for content_type in [
            "text/html",
            "image/svg+xml",
            "video/a+xml",
            "image/png;,text/html",
            "application/octet-stream",
        ] {
            assert_eq!(disposition(content_type, false), saved);
        }
    }
}
