use std::sync::Arc;

use runelink_types::Host;
use serde::de::DeserializeOwned;
use url::Url;

use crate::{
    actors::Actors, asset_storage::AssetStorage, asset_uploads::AssetUploads,
    asset_urls::HostUrls, config::HostConfig, db::DbPool,
    key_manager::KeyManager, oauth::AuthorizationCodes,
    peer_policy::PeerPolicy, presence::Presence, ws,
};

const MAX_RESPONSE_BYTES: usize = 64 * 1024;

pub type JwksCache = std::collections::HashMap<
    runelink_types::Host,
    crate::jwks_resolver::CachedJwks,
>;

#[derive(Clone, Debug)]
pub struct AppState {
    pub config: Arc<HostConfig>,
    pub db_pool: Arc<DbPool>,
    pub http_client: reqwest::Client,
    pub peer_policy: PeerPolicy,
    pub client_ws_manager: ws::ClientWsManager,
    pub federation_ws_manager: ws::FederationWsManager,
    pub key_manager: KeyManager,
    pub asset_storage: Arc<dyn AssetStorage>,
    pub asset_uploads: AssetUploads,
    pub asset_urls: HostUrls,
    pub jwks_cache: Arc<tokio::sync::RwLock<JwksCache>>,
    pub actors: Actors,
    pub presence: Presence,
    pub authorization_codes: AuthorizationCodes,
}

impl AppState {
    /// Fetches a JSON document from a URL that isn't trusted, so only from an
    /// address the peer policy allows, and up to a limited size. Whoever named
    /// the URL must not see why this fails.
    pub async fn fetch_json<T: DeserializeOwned>(
        &self,
        url: Url,
    ) -> Result<T, String> {
        // The HTTP client's resolver checks host names, but not literal IPs.
        let is_allowed = url
            .host_str()
            .and_then(|host| Host::parse(host).ok())
            .is_some_and(|host| self.peer_policy.allows_literal(&host));
        if !is_allowed {
            return Err("the peer policy refuses its address".into());
        }
        let mut response = self
            .http_client
            .get(url)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status();
        if !status.is_success() {
            return Err(status.to_string());
        }
        let mut body = Vec::new();
        while let Some(chunk) =
            response.chunk().await.map_err(|e| e.to_string())?
        {
            if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
                return Err("the response is too large".into());
            }
            body.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&body).map_err(|e| e.to_string())
    }
}
