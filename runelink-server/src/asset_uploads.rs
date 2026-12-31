//! Files that clients upload, until they are in the host's asset storage, and
//! the cleanup of those that aren't needed.

use std::{
    collections::{HashMap, hash_map},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError},
};

use axum::body::Body;
use futures_util::{StreamExt, stream};
use runelink_types::asset::{Asset, AssetId};
use time::{Duration, OffsetDateTime};
use tokio::{
    fs::File,
    io::AsyncWriteExt,
    sync::{Notify, Semaphore},
};

use crate::{
    asset_storage::{MAX_CONCURRENT_FILES, remove_file, storage_error},
    config::HostConfig,
    error::{ApiError, ApiResult},
    media_metadata, queries,
    state::AppState,
};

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
pub struct AssetUploads {
    dir: PathBuf,
    min_free_bytes: u64,
    claims: Claims,
}

/// The claimed assets, with what tells an upload to stop.
type Claims = Arc<Mutex<HashMap<AssetId, Arc<Notify>>>>;

/// Keeps others from uploading, completing, or deleting an asset's file until
/// dropped.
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

/// A received file, which is deleted when this is dropped, unless it was moved.
/// Until then, its asset is claimed.
pub struct PartFile {
    pub path: PathBuf,
    claim: Claim,
}

impl Drop for PartFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl AssetUploads {
    /// Open the host's asset directory, creating it if needed so that only its
    /// owner can read it.
    pub fn open(config: &HostConfig) -> io::Result<Self> {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&config.asset_dir)?;
        Ok(Self {
            dir: config.asset_dir.clone(),
            min_free_bytes: config.min_free_disk_bytes,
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
    pub fn cancel(&self, asset_id: AssetId) {
        let claims = self.claims.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(cancelled) = claims.get(&asset_id) {
            // Kept for an upload that is about to start
            cancelled.notify_one();
        }
    }

    /// Receive an asset's file, and remove its metadata, unless the asset is
    /// deleted first.
    pub async fn receive(
        &self,
        claim: Claim,
        asset: &Asset,
        body: Body,
    ) -> ApiResult<PartFile> {
        let path = self.part_path(claim.asset_id);
        let part = PartFile { path, claim };
        tokio::select! {
            result = self.write_part(&part.path, asset.size, body) => result?,
            () = part.claim.cancelled.notified() => {
                return Err(ApiError::NotFound);
            }
        }
        Ok(part)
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

    fn part_path(&self, asset_id: AssetId) -> PathBuf {
        self.dir.join(format!("{asset_id}.part"))
    }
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
    let uploaded_before = OffsetDateTime::now_utc() - UNATTACHED_LIFETIME;
    queries::assets::delete_all_unattached(pool, uploaded_before).await?;
    let asset_ids = queries::assets::get_deleted_files(pool).await?;
    stream::iter(asset_ids)
        .for_each_concurrent(MAX_CONCURRENT_FILES, async |asset_id| {
            if let Err(error) = delete_file(state, asset_id).await {
                log::warn!("Failed to delete the file of {asset_id}: {error}");
            }
        })
        .await;
    Ok(())
}

async fn delete_file(state: &AppState, asset_id: AssetId) -> ApiResult<()> {
    let uploads = &state.asset_uploads;
    let Ok(_claim) = uploads.claim(asset_id) else {
        // Left for the next time
        uploads.cancel(asset_id);
        return Ok(());
    };
    // Left if the host stopped during its upload
    remove_file(&uploads.part_path(asset_id)).await?;
    // Left if it wasn't moved to the storage that the host uses now
    remove_file(&uploads.dir.join(asset_id.to_string())).await?;
    state.asset_storage.delete(asset_id).await?;
    queries::assets::forget_deleted_file(&*state.db_pool, asset_id).await
}
