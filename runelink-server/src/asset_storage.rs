//! The files of assets, which are kept in a directory, and the signed URLs
//! that clients upload and download them with.

use std::{
    collections::{HashMap, hash_map},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::StreamExt;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use runelink_types::{
    asset::{Asset, AssetId},
    user::UserRef,
};
use serde::{Deserialize, Serialize};
use time::{Duration, OffsetDateTime};
use tokio::{
    fs::{self, File},
    io::AsyncWriteExt,
    sync::{Notify, Semaphore},
};
use tower_http::services::ServeFile;

use crate::{
    config::HostConfig,
    error::{ApiError, ApiResult},
    key_manager::KeyManager,
    media_metadata, queries,
    state::AppState,
};

/// How long signed URLs work for new requests. Requests that started before
/// may take longer.
const URL_LIFETIME: Duration = Duration::minutes(5);

/// How long it may take to upload an asset, and then to attach it to a message,
/// before a cleanup deletes it.
const UNATTACHED_LIFETIME: Duration = Duration::hours(1);

/// How long an upload may go without sending anything.
const UPLOAD_IDLE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(60);

/// How many files can have their metadata removed at once, which takes several
/// MiB of memory for some.
static METADATA_REMOVALS: Semaphore = Semaphore::const_new(2);

const CLEANUP_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(60);

#[derive(Clone, Debug)]
pub struct AssetStorage {
    dir: PathBuf,
    min_free_bytes: u64,
    api_url: String,
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
    claims: Claims,
}

/// The claimed assets, with what tells an upload to stop.
type Claims = Arc<Mutex<HashMap<AssetId, Arc<Notify>>>>;

/// What a signed URL is for, which is the audience of its token, so that no
/// other token of the host works as one.
#[derive(Clone, Copy, Debug)]
pub enum Operation {
    Upload,
    Download,
}

impl Operation {
    fn audience(self) -> &'static str {
        match self {
            Self::Upload => "runelink-asset-upload",
            Self::Download => "runelink-asset-download",
        }
    }
}

#[derive(Serialize, Deserialize)]
struct UrlClaims {
    aud: String,
    sub: AssetId,
    /// Who the URL was given to, so that its use can be traced to them.
    user: Option<UserRef>,
    exp: i64,
}

/// Keeps others from uploading or deleting an asset's file until dropped.
pub struct Claim {
    asset_id: AssetId,
    cancelled: Arc<Notify>,
    claims: Claims,
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.claims
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.asset_id);
    }
}

/// Deletes an incomplete file when dropped, such as when its client
/// disconnects, which does nothing once it was renamed.
pub struct PartFile(PathBuf);

impl Drop for PartFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl AssetStorage {
    /// Open the host's asset directory, creating it if needed so that only its
    /// owner can read it.
    pub fn open(config: &HostConfig, keys: &KeyManager) -> io::Result<Self> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&config.asset_dir)?;
        Ok(Self {
            dir: config.asset_dir.clone(),
            min_free_bytes: config.min_free_disk_bytes,
            api_url: config.api_url(),
            encoding_key: keys.private_key.clone(),
            decoding_key: keys.decoding_key.clone(),
            claims: Arc::default(),
        })
    }

    /// Check that the directory's disk has room for some more bytes.
    pub fn check_free_space(&self, bytes: u64) -> ApiResult<()> {
        let free = fs4::available_space(&self.dir).map_err(storage_error)?;
        if free < self.min_free_bytes.saturating_add(bytes) {
            log::warn!("Refused an upload, since the disk is full");
            return Err(ApiError::Conflict(
                "The host is out of space for files".into(),
            ));
        }
        Ok(())
    }

    /// A URL for a user, which anyone who has it can use, and when it expires.
    pub fn sign_url(
        &self,
        operation: Operation,
        asset_id: AssetId,
        user: Option<&UserRef>,
    ) -> ApiResult<(String, OffsetDateTime)> {
        let expires_at = (OffsetDateTime::now_utc() + URL_LIFETIME)
            .replace_nanosecond(0)
            .expect("0 is a valid nanosecond");
        let claims = UrlClaims {
            aud: operation.audience().into(),
            sub: asset_id,
            user: user.cloned(),
            exp: expires_at.unix_timestamp(),
        };
        let token = jsonwebtoken::encode(
            &Header::new(Algorithm::EdDSA),
            &claims,
            &self.encoding_key,
        )
        .map_err(|e| ApiError::Internal(format!("signing a URL: {e}")))?;
        Ok((format!("{}/asset_files/{token}", self.api_url), expires_at))
    }

    /// The asset that a signed URL's token is for, and whom it was given to.
    pub fn verify_token(
        &self,
        operation: Operation,
        token: &str,
    ) -> ApiResult<(AssetId, Option<UserRef>)> {
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_audience(&[operation.audience()]);
        validation.leeway = 0;
        jsonwebtoken::decode::<UrlClaims>(
            token,
            &self.decoding_key,
            &validation,
        )
        .map(|token| (token.claims.sub, token.claims.user))
        .map_err(|_| ApiError::AuthError("Invalid or expired URL".into()))
    }

    /// Claim an asset's file, unless someone else has.
    pub fn claim(&self, asset_id: AssetId) -> ApiResult<Claim> {
        let mut claims =
            self.claims.lock().unwrap_or_else(PoisonError::into_inner);
        let hash_map::Entry::Vacant(entry) = claims.entry(asset_id) else {
            return Err(ApiError::Conflict(
                "The file is still being uploaded".into(),
            ));
        };
        let cancelled = entry.insert(Arc::default()).clone();
        Ok(Claim {
            asset_id,
            cancelled,
            claims: self.claims.clone(),
        })
    }

    /// Stop the upload of a deleted asset, if it is running.
    pub fn cancel_upload(&self, asset_id: AssetId) {
        let claims = self.claims.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cancelled) = claims.get(&asset_id) {
            // Kept for an upload that is about to start
            cancelled.notify_one();
        }
    }

    /// Receive an asset's file, which is only used once it is published.
    pub async fn receive(
        &self,
        claim: &Claim,
        asset: &Asset,
        body: Body,
    ) -> ApiResult<PartFile> {
        let part = PartFile(self.part_path(claim.asset_id));
        tokio::select! {
            result = self.write_part(&part.0, asset.size, body) => result?,
            () = claim.cancelled.notified() => return Err(ApiError::NotFound),
        }
        Ok(part)
    }

    /// Store a received file, replacing any earlier upload of the asset.
    pub fn publish(&self, claim: &Claim, part: PartFile) -> ApiResult<()> {
        // Not async, since that could still rename it after being cancelled
        std::fs::rename(&part.0, self.path(claim.asset_id))
            .map_err(storage_error)
    }

    async fn write_part(
        &self,
        path: &Path,
        size: u64,
        body: Body,
    ) -> ApiResult<()> {
        let wrong_size = || {
            ApiError::BadRequest(format!(
                "The file must be {size} bytes, as given when creating its asset"
            ))
        };
        // Not async, since that could still replace a later upload's part after
        // being cancelled
        let file = std::fs::File::options()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(path)
            .map_err(storage_error)?;
        let mut file = File::from_std(file);
        let mut stream = body.into_data_stream();
        let mut written = 0;
        while let Some(chunk) =
            tokio::time::timeout(UPLOAD_IDLE_TIMEOUT, stream.next())
                .await
                .map_err(|_| {
                    ApiError::BadRequest("The upload took too long".into())
                })?
        {
            let chunk = chunk.map_err(|error| {
                ApiError::BadRequest(format!("The upload failed: {error}"))
            })?;
            written += chunk.len() as u64;
            if written > size {
                return Err(wrong_size());
            }
            self.check_free_space(chunk.len() as u64)?;
            file.write_all(&chunk).await.map_err(storage_error)?;
        }
        if written != size {
            return Err(wrong_size());
        }
        // Syncing alone doesn't report whether the last write failed
        file.flush().await.map_err(storage_error)?;
        let file = file.into_std().await;
        let permit = METADATA_REMOVALS
            .acquire()
            .await
            .map_err(|e| ApiError::Internal(e.to_string()))?;
        tokio::task::spawn_blocking(move || {
            // This goes on even if the upload is cancelled
            let _permit = permit;
            media_metadata::remove(&file)?;
            file.sync_all()
        })
        .await
        .map_err(|e| ApiError::Internal(format!("removing metadata: {e}")))?
        .map_err(|error| match error.kind() {
            io::ErrorKind::InvalidData => {
                log::info!("Refused a damaged photo or video: {error}");
                ApiError::BadRequest(
                    "The photo or video is damaged, so its metadata, such as \
                     its location, can't be removed"
                        .into(),
                )
            }
            _ => storage_error(error),
        })
    }

    /// The size of an asset's file, or `None` if it wasn't uploaded.
    pub async fn size(&self, asset_id: AssetId) -> ApiResult<Option<u64>> {
        match fs::metadata(self.path(asset_id)).await {
            Ok(metadata) => Ok(Some(metadata.len())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(storage_error(error)),
        }
    }

    /// Keep a power loss from undoing which files were published.
    pub async fn sync(&self) -> ApiResult<()> {
        // Windows has no such way to sync a directory
        #[cfg(unix)]
        File::open(&self.dir)
            .await
            .map_err(storage_error)?
            .sync_all()
            .await
            .map_err(storage_error)?;
        Ok(())
    }

    /// Respond to a download, including of a range of the file.
    pub async fn serve(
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
        let file_name = utf8_percent_encode(&asset.name, NON_ALPHANUMERIC);
        for (name, value) in [
            (header::CONTENT_TYPE, asset.content_type.as_str()),
            (
                header::CONTENT_DISPOSITION,
                &format!("attachment; filename*=UTF-8''{file_name}"),
            ),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; sandbox",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
            (header::CACHE_CONTROL, "private, max-age=3600"),
        ] {
            let value = HeaderValue::from_str(value).map_err(|_| {
                ApiError::Internal(format!("Invalid {name} of an asset"))
            })?;
            headers.insert(name, value);
        }
        Ok(response)
    }

    async fn delete(&self, claim: &Claim) -> io::Result<()> {
        // A part is only left if the host stopped during its upload
        for path in [self.path(claim.asset_id), self.part_path(claim.asset_id)]
        {
            match fs::remove_file(path).await {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(error);
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn path(&self, asset_id: AssetId) -> PathBuf {
        self.dir.join(asset_id.to_string())
    }

    fn part_path(&self, asset_id: AssetId) -> PathBuf {
        self.dir.join(format!("{asset_id}.part"))
    }
}

fn storage_error(error: io::Error) -> ApiError {
    log::error!("Asset storage failed: {error}");
    ApiError::Internal("Asset storage failed".into())
}

/// Deletes unattached assets and the files of deleted assets, for as long as
/// the host runs.
pub async fn run_cleanup(state: AppState) {
    loop {
        if let Err(error) = clean_up(&state).await {
            log::warn!("Failed to clean up assets: {error}");
        }
        tokio::time::sleep(CLEANUP_INTERVAL).await;
    }
}

async fn clean_up(state: &AppState) -> ApiResult<()> {
    let pool = &*state.db_pool;
    let storage = &state.asset_storage;
    let uploaded_before = OffsetDateTime::now_utc() - UNATTACHED_LIFETIME;
    queries::assets::delete_all_unattached(pool, uploaded_before).await?;

    let mut deleted = Vec::new();
    for asset_id in queries::assets::get_deleted_files(pool).await? {
        let Ok(claim) = storage.claim(asset_id) else {
            // Left for the next time
            storage.cancel_upload(asset_id);
            continue;
        };
        match storage.delete(&claim).await {
            Ok(()) => deleted.push(asset_id),
            Err(error) => {
                log::warn!("Failed to delete the file of {asset_id}: {error}");
            }
        }
    }
    queries::assets::forget_deleted_files(pool, &deleted).await
}
