use std::{
    io,
    path::{Path, PathBuf},
};

use async_trait::async_trait;
use axum::{
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use runelink_types::{
    asset::{Asset, AssetId, AssetUrl},
    user::UserRef,
};
use tokio::fs;
use tower_http::services::ServeFile;

use super::{
    AssetStorage, FILE_CACHE_CONTROL, SignedUrls, content_disposition,
    remove_file, storage_error,
};
use crate::{
    asset_urls::{HostUrls, Operation},
    error::{ApiError, ApiResult},
};

/// Stores files in the host's asset directory, and serves them itself.
#[derive(Debug)]
pub struct DiskStorage {
    dir: PathBuf,
    urls: HostUrls,
}

impl DiskStorage {
    pub fn new(dir: PathBuf, urls: HostUrls) -> Self {
        Self { dir, urls }
    }

    fn path(&self, asset_id: AssetId) -> PathBuf {
        self.dir.join(asset_id.to_string())
    }
}

#[async_trait]
impl AssetStorage for DiskStorage {
    async fn store(&self, asset: &Asset, path: &Path) -> ApiResult<()> {
        fs::rename(path, self.path(asset.id))
            .await
            .map_err(storage_error)?;
        // Keeps a power loss from undoing it. Windows has no such way to sync a
        // directory.
        #[cfg(unix)]
        fs::File::open(&self.dir)
            .await
            .map_err(storage_error)?
            .sync_all()
            .await
            .map_err(storage_error)?;
        Ok(())
    }

    async fn size(&self, asset_id: AssetId) -> ApiResult<Option<u64>> {
        match fs::metadata(self.path(asset_id)).await {
            Ok(metadata) => Ok(Some(metadata.len())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(storage_error(error)),
        }
    }

    async fn delete(&self, asset_id: AssetId) -> ApiResult<()> {
        remove_file(&self.path(asset_id)).await
    }

    fn sign_urls(
        &self,
        asset_ids: Vec<AssetId>,
        user: Option<&UserRef>,
    ) -> SignedUrls {
        let sign = |asset_id| {
            let (url, expires_at) =
                self.urls.sign(Operation::Download, asset_id, user)?;
            Ok(AssetUrl {
                asset_id,
                url,
                expires_at,
            })
        };
        SignedUrls::Ready(asset_ids.into_iter().map(sign).collect())
    }

    async fn serve(
        &self,
        asset: &Asset,
        request: Request,
    ) -> ApiResult<Response> {
        let mut response = ServeFile::new(self.path(asset.id))
            .ignore_multi_range_requests(true)
            .try_call(request)
            .await
            .map_err(|error| {
                if error.kind() == io::ErrorKind::NotFound {
                    log::error!("The file of {} is missing", asset.id);
                    return ApiError::NotFound;
                }
                storage_error(error)
            })?
            .into_response();
        let status = response.status();
        if !status.is_success() && status != StatusCode::NOT_MODIFIED {
            return Ok(response);
        }
        let headers = response.headers_mut();
        // Uploaders choose what files contain and say they are, so a browser
        // must never show one as a page of this host.
        for (name, value) in [
            (header::CONTENT_TYPE, asset.content_type.as_str()),
            (header::CONTENT_DISPOSITION, &content_disposition(asset)),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, FILE_CACHE_CONTROL),
        ] {
            let value = HeaderValue::from_str(value).map_err(|_| {
                ApiError::Internal(format!("Invalid {name} of an asset"))
            })?;
            headers.insert(name, value);
        }
        Ok(response)
    }
}
