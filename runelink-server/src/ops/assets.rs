use std::{
    collections::{HashMap, hash_map::Entry},
    time::Duration,
};

use runelink_types::{
    asset::{
        Asset, AssetId, AssetRef, AssetStoreLimits, AssetStoreLimitsUpdate,
        AssetUpload, AssetUrl, AssetUrls, MAX_ASSET_URLS, NewAsset,
        UserAssetLimits, UserAssetLimitsUpdate, format_size,
    },
    channel::{TextChannelId, TextChannelRef},
    host::Host,
    message::Message,
    user::UserRef,
    ws::{ClientWsUpdate, FederationWsReply, FederationWsRequest},
};
use sqlx::PgConnection;
use tokio::time::timeout;

use super::federation;
use crate::{
    asset_storage::{SignedUrls, urls_or_none},
    asset_urls::Operation,
    auth::Session,
    config::Locality,
    error::{ApiError, ApiResult},
    ids::ConnId,
    queries::{self, assets::MIN_COUNTED_BYTES},
    state::AppState,
};

/// How long messages wait for the URLs of their attachments, which another host
/// may not send.
const MAX_URL_WAIT: Duration = Duration::from_secs(5);

/// Start uploading a file to the asset store that a text channel's messages use.
pub async fn create(
    state: &AppState,
    session: &Session,
    text_channel_ref: &TextChannelRef,
    new_asset: &NewAsset,
) -> ApiResult<AssetUpload> {
    match state.config.locality(&text_channel_ref.host) {
        Locality::Local => {
            new_asset.validate().map_err(|(field, error)| {
                ApiError::invalid_field(field, error)
            })?;
            let uploader = session.require_user_ref()?;
            let mut tx = state.db_pool.begin().await?;
            let asset = queries::assets::insert(
                &mut *tx,
                text_channel_ref.id,
                uploader,
                new_asset,
            )
            .await?;
            count_and_check_limits(
                state,
                &mut tx,
                text_channel_ref.id,
                uploader,
                &asset,
            )
            .await?;
            state.asset_uploads.check_free_space(new_asset.size)?;
            tx.commit().await?;
            let (url, expires_at) = state.asset_urls.sign(
                Operation::Upload,
                asset.id,
                Some(uploader),
            )?;
            Ok(AssetUpload {
                asset,
                url,
                expires_at,
            })
        }
        Locality::Remote(host) => {
            let upload = federation::request!(
                state,
                host,
                Some(session),
                FederationWsRequest::AssetsCreate {
                    text_channel_id: text_channel_ref.id,
                    new_asset: new_asset.clone(),
                },
                FederationWsReply::AssetsCreate(upload) => upload
            )?;
            check_remote_url(state, host, &upload.url)?;
            Ok(upload)
        }
    }
}

/// Count a new asset towards its uploader's daily limit, and check that it is
/// within that and the other limits. It counts from now on, even if its upload
/// never finishes.
async fn count_and_check_limits(
    state: &AppState,
    conn: &mut PgConnection,
    text_channel_id: TextChannelId,
    uploader: &UserRef,
    asset: &Asset,
) -> ApiResult<()> {
    let config = &state.config;
    let host = config.public_host();
    let counted = asset.size.max(MIN_COUNTED_BYTES);
    queries::assets::count_upload(&mut *conn, uploader, counted).await?;
    let user =
        queries::assets::get_user_limits(&mut *conn, config, uploader).await?;
    if asset.size > user.file_size.bytes {
        return Err(ApiError::invalid_field(
            "size",
            format!(
                "Your files on {host} can be at most {}",
                format_size(user.file_size.bytes)
            ),
        ));
    }
    if user.uploaded_today_bytes > user.daily_upload.bytes {
        return Err(ApiError::Conflict(format!(
            "You can upload at most {} to {host} per day, which starts at \
             midnight UTC",
            format_size(user.daily_upload.bytes)
        )));
    }
    let total_size =
        queries::assets::lock_store_limit(&mut *conn, text_channel_id).await?;
    if let Some(total_size) = total_size {
        let store =
            queries::assets::get_store_limits(conn, text_channel_id).await?;
        if store.used_bytes > total_size {
            return Err(ApiError::Conflict(format!(
                "This channel's files can take up at most {}",
                format_size(total_size)
            )));
        }
    }
    Ok(())
}

/// Get how much a user of any host can upload to this host.
pub async fn get_user_limits(
    state: &AppState,
    user_ref: &UserRef,
) -> ApiResult<UserAssetLimits> {
    queries::assets::get_user_limits(&*state.db_pool, &state.config, user_ref)
        .await
}

pub async fn update_user_limits(
    state: &AppState,
    user_ref: &UserRef,
    update: &UserAssetLimitsUpdate,
) -> ApiResult<UserAssetLimits> {
    queries::assets::update_user_limits(&*state.db_pool, user_ref, update)
        .await?;
    get_user_limits(state, user_ref).await
}

/// Get how much the asset store that a text channel's messages use can hold.
pub async fn get_store_limits(
    state: &AppState,
    text_channel_ref: &TextChannelRef,
) -> ApiResult<AssetStoreLimits> {
    if state.config.locality(&text_channel_ref.host).is_remote() {
        return Err(ApiError::BadRequest(
            "Host admins only manage the limits of their own host".into(),
        ));
    }
    queries::assets::get_store_limits(&*state.db_pool, text_channel_ref.id)
        .await
}

pub async fn update_store_limits(
    state: &AppState,
    text_channel_ref: &TextChannelRef,
    update: &AssetStoreLimitsUpdate,
) -> ApiResult<AssetStoreLimits> {
    // Fails for channels of other hosts
    get_store_limits(state, text_channel_ref).await?;
    if let Some(total_size) = update.total_size {
        queries::assets::update_store_limit(
            &*state.db_pool,
            text_channel_ref.id,
            total_size,
        )
        .await?;
    }
    get_store_limits(state, text_channel_ref).await
}

/// Clients and this host's tools send files to, or read files from, the URLs a
/// host gives them, which must be as secure as the host. They may be of another
/// host, such as of a storage service.
pub fn check_remote_url(
    state: &AppState,
    host: &Host,
    url: &str,
) -> ApiResult<()> {
    // AI models put them in quotes in shell commands
    let is_plain = url
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "-._~:/?#[]@!&*+,=%".contains(c));
    let is_valid = is_plain
        // Clients may not parse a scheme in uppercase
        && (url.starts_with("https://")
            || !state.config.secure && url.starts_with("http://"))
        && url::Url::parse(url)
            .is_ok_and(|url| state.peer_policy.allows_literal(&url));
    if !is_valid {
        return Err(ApiError::Internal(format!(
            "{host} replied with an invalid file URL"
        )));
    }
    Ok(())
}

/// Finish an upload, so that the asset can be used. Finishing it again does
/// nothing.
pub async fn complete(
    state: &AppState,
    session: &Session,
    asset_ref: &AssetRef,
) -> ApiResult<Asset> {
    match state.config.locality(&asset_ref.host) {
        Locality::Local => {
            let stored =
                queries::assets::get_by_id(&*state.db_pool, asset_ref.id)
                    .await?;
            if stored.is_complete {
                return Ok(stored.asset);
            }
            // Not while it is uploaded again, which would change it
            let claim = state.asset_uploads.claim(asset_ref.id)?;
            let (state, asset) = (state.clone(), stored.asset);
            // Goes on if the client disconnects, since the database may still
            // complete it, and until then it must stay claimed
            tokio::spawn(async move {
                let _claim = claim;
                let size = state.asset_storage.size(asset.id).await?;
                if size != Some(asset.size) {
                    return Err(ApiError::Conflict(
                        "The file wasn't uploaded yet".into(),
                    ));
                }
                queries::assets::complete(&*state.db_pool, asset.id).await?;
                Ok(asset)
            })
            .await
            .map_err(|e| ApiError::Internal(format!("completing: {e}")))?
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::AssetsComplete {
                asset_id: asset_ref.id,
            },
            FederationWsReply::AssetsComplete(asset) => asset
        ),
    }
}

/// Delete an asset that was never attached to a message.
pub async fn delete(
    state: &AppState,
    session: &Session,
    asset_ref: &AssetRef,
) -> ApiResult<()> {
    match state.config.locality(&asset_ref.host) {
        Locality::Local => {
            let is_deleted = queries::assets::delete_unattached(
                &*state.db_pool,
                asset_ref.id,
            )
            .await?;
            if !is_deleted {
                return Err(ApiError::Conflict(
                    "The file is attached to a message, so delete that instead"
                        .into(),
                ));
            }
            state.asset_uploads.cancel(asset_ref.id);
            Ok(())
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::AssetsDelete {
                asset_id: asset_ref.id,
            },
            FederationWsReply::AssetsDelete => ()
        ),
    }
}

/// Get URLs to download assets of a host, leaving out those that don't exist
/// or that the user can't read. With `download`, browsers save them, rather
/// than show those they can.
pub async fn get_urls(
    state: &AppState,
    session: &Session,
    host: &Host,
    asset_ids: &[AssetId],
    download: bool,
) -> ApiResult<Vec<AssetUrl>> {
    if asset_ids.len() > MAX_ASSET_URLS {
        return Err(ApiError::invalid_field(
            "asset_ids",
            format!(
                "At most {MAX_ASSET_URLS} file URLs can be fetched at once"
            ),
        ));
    }
    match state.config.locality(host) {
        Locality::Local => {
            let assets = queries::assets::get_complete_with_owners(
                &state.db_pool,
                asset_ids,
            )
            .await?;
            let mut can_read = HashMap::new();
            let mut readable = Vec::new();
            for (asset, owner) in assets {
                let can_read = match can_read.entry(owner) {
                    Entry::Occupied(entry) => *entry.get(),
                    Entry::Vacant(entry) => {
                        let reader = auth::reader(host, owner, session);
                        *entry.insert(session.meets(state, reader).await?)
                    }
                };
                if can_read {
                    readable.push(asset);
                }
            }
            state
                .asset_storage
                .sign_urls(readable, session.user_ref.as_ref(), download)
                .wait()
                .await
        }
        Locality::Remote(host) => {
            let urls = federation::request!(
                state,
                host,
                Some(session),
                FederationWsRequest::AssetsGetUrls {
                    asset_ids: asset_ids.to_vec(),
                    download,
                },
                FederationWsReply::AssetsGetUrls(urls) => urls
            )?;
            for url in &urls {
                check_remote_url(state, host, &url.url)?;
            }
            Ok(urls)
        }
    }
}

/// URLs of the attachments of messages on a host, which the user can read.
/// They are waited for, unless `deferred_to` is a connection to send those to
/// that take longer. Without them, messages are still useful, so this never
/// fails or waits for long.
pub async fn urls_of_messages(
    state: &AppState,
    session: &Session,
    host: &Host,
    messages: &[Message],
    deferred_to: Option<ConnId>,
) -> AssetUrls {
    let assets: Vec<_> = messages
        .iter()
        .flat_map(|message| &message.attachments)
        .take(MAX_ASSET_URLS)
        .cloned()
        .collect();
    if assets.is_empty() {
        return AssetUrls::default();
    }
    let asset_ids: Vec<_> = assets.iter().map(|asset| asset.id).collect();
    let signed = match state.config.locality(host) {
        Locality::Local => state.asset_storage.sign_urls(
            assets,
            session.user_ref.as_ref(),
            false,
        ),
        Locality::Remote(host) => {
            let (state, session) = (state.clone(), session.clone());
            let (host, asset_ids) = (host.clone(), asset_ids.clone());
            SignedUrls::Deferred(Box::pin(async move {
                get_urls(&state, &session, &host, &asset_ids, false).await
            }))
        }
    };
    match (signed, deferred_to, &session.user_ref) {
        (SignedUrls::Deferred(urls), Some(conn_id), Some(user_ref)) => {
            let clients = state.client_ws_manager.clone();
            let (host, user_ref) = (host.clone(), user_ref.clone());
            tokio::spawn(async move {
                let update = ClientWsUpdate::AssetUrlsUpdated {
                    host,
                    urls: urls_or_none(urls.await),
                };
                clients
                    .send_update_to_connection_as(conn_id, &user_ref, update)
                    .await;
            });
            AssetUrls {
                deferred_asset_urls: asset_ids,
                ..Default::default()
            }
        }
        (urls, ..) => {
            let urls = timeout(MAX_URL_WAIT, urls.wait()).await;
            urls_or_none(urls.unwrap_or_else(|_| {
                Err(ApiError::Internal(format!("{host} took too long")))
            }))
        }
    }
}

/// Auth requirements for asset operations.
///
/// Requests for another host only require client auth here, since the owning
/// host authorizes them.
pub mod auth {
    use runelink_types::channel::TextChannelOwner;

    use super::*;
    use crate::{
        auth::{Principal, Requirement as Req},
        ops::messages::{
            self,
            auth::{owner_member, owner_reader},
        },
    };

    /// Whoever can post in the text channel, as its actor checks.
    pub async fn create(
        state: &AppState,
        text_channel_ref: &TextChannelRef,
    ) -> ApiResult<Req> {
        messages::auth::get_by_text_channel(state, text_channel_ref).await
    }

    async fn uploader(state: &AppState, asset_id: AssetId) -> ApiResult<Req> {
        let stored =
            queries::assets::get_by_id(&*state.db_pool, asset_id).await?;
        // None once their account was deleted
        let uploader = stored.uploader.ok_or(ApiError::NotFound)?;
        Ok(Req::KnownTo(uploader))
    }

    /// Only the uploader completes and deletes an upload. Others can't tell it
    /// from a missing one.
    pub async fn manage(
        state: &AppState,
        asset_ref: &AssetRef,
    ) -> ApiResult<Req> {
        if state.config.locality(&asset_ref.host).is_remote() {
            return Ok(Req::Client);
        }
        Ok(uploader(state, asset_ref.id).await?.client_only())
    }

    /// Any user, since those that they can't read are left out.
    pub fn get_urls() -> Req {
        Req::Client
    }

    /// Whoever gets and changes the limits of users and asset stores.
    pub fn limits() -> Req {
        Req::HostAdmin.client_only()
    }

    /// Whoever can read messages in an asset's server or DM channel.
    pub(super) fn reader(
        host: &Host,
        owner: TextChannelOwner,
        session: &Session,
    ) -> Req {
        match session.principal {
            Principal::Client(_) => owner_reader(host, owner),
            Principal::Federation(_) => owner_member(host, owner),
        }
    }

    pub mod federated {
        use super::*;

        pub async fn create(
            state: &AppState,
            text_channel_id: TextChannelId,
        ) -> ApiResult<Req> {
            messages::auth::federated::get_by_text_channel(
                state,
                text_channel_id,
            )
            .await
        }

        pub async fn manage(
            state: &AppState,
            asset_id: AssetId,
        ) -> ApiResult<Req> {
            Ok(uploader(state, asset_id).await?.federated_only())
        }

        /// Like [`super::get_urls`].
        pub fn get_urls() -> Req {
            Req::Federation
        }
    }
}
