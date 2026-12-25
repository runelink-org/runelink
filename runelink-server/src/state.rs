use std::sync::Arc;

use crate::{
    actors::Actors, config::HostConfig, db::DbPool, key_manager::KeyManager,
    peer_policy::PeerPolicy, presence::Presence,
    read_position_order::ReadPositionOrder, ws,
};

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
    pub jwks_cache: Arc<tokio::sync::RwLock<JwksCache>>,
    pub actors: Actors,
    pub presence: Presence,
    pub read_position_order: ReadPositionOrder,
}

#[cfg(test)]
impl AppState {
    /// A host on a migrated test database, with a key of its own.
    pub async fn for_test(database_url: String) -> Self {
        let db_pool = Arc::new(DbPool::connect(&database_url).await.unwrap());
        let key_dir = std::env::temp_dir()
            .join(format!("runelink-test-{}", uuid::Uuid::new_v4()));
        let key_manager =
            KeyManager::load_or_generate(key_dir.clone()).unwrap();
        std::fs::remove_dir_all(key_dir).unwrap();
        let config = Arc::new(HostConfig::for_test(database_url));
        let presence = Presence::new().0;
        let client_ws_manager = ws::ClientWsManager::new(presence.clone());
        let federation_ws_manager = ws::FederationWsManager::new();
        let read_position_order = ReadPositionOrder::new();
        let actors = Actors::new(crate::actors::ActorCtx::new(
            db_pool.clone(),
            config.clone(),
            client_ws_manager.clone(),
            federation_ws_manager.clone(),
            read_position_order.clone(),
        ));
        Self {
            config,
            db_pool,
            http_client: reqwest::Client::new(),
            peer_policy: PeerPolicy::AnyAddress,
            client_ws_manager,
            federation_ws_manager,
            key_manager,
            jwks_cache: Arc::default(),
            actors,
            presence,
            read_position_order,
        }
    }
}
