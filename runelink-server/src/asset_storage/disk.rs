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
    content_type, remove_file, storage_error,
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
        assets: Vec<Asset>,
        user: Option<&UserRef>,
        download: bool,
    ) -> SignedUrls {
        let sign = |asset: Asset| {
            let (mut url, expires_at) =
                self.urls.sign(Operation::Download, asset.id, user)?;
            if download {
                // Not signed, since either is safe
                url.push_str("?download=true");
            }
            Ok(AssetUrl {
                asset_id: asset.id,
                url,
                expires_at,
            })
        };
        SignedUrls::Ready(assets.into_iter().map(sign).collect())
    }

    async fn serve(
        &self,
        asset: &Asset,
        request: Request,
    ) -> ApiResult<Response> {
        let download = request.uri().query() == Some("download=true");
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
        // must never run one as a page of this host.
        for (name, value) in [
            (header::CONTENT_TYPE, content_type(asset)),
            (
                header::CONTENT_DISPOSITION,
                &content_disposition(asset, download),
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                // Browsers' own media pages need these. Some browsers don't
                // show PDFs with `sandbox`.
                "default-src 'none'; media-src 'self'; \
                 style-src 'unsafe-inline'",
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
