use std::{collections::HashMap, sync::Arc};

use axum::serve::{Listener, ListenerExt};
use clap::{Parser, Subcommand};
use sqlx::migrate::Migrator;
use tokio::{net::TcpListener, sync::RwLock, task::JoinSet};

use crate::{
    actors::{ActorCtx, Actors},
    asset_uploads::AssetUploads,
    asset_urls::HostUrls,
    config::HostConfig,
    key_manager::KeyManager,
    oauth::AuthorizationCodes,
    peer_policy::PeerPolicy,
    state::AppState,
};

mod actors;
mod admission;
mod api;
mod asset_storage;
mod asset_uploads;
mod asset_urls;
mod auth;
mod auth_service;
mod bearer_auth;
mod calls;
mod capabilities;
mod channel_tree;
mod config;
mod db;
mod error;
mod ids;
mod jwks_resolver;
mod key_manager;
mod mcp;
mod media_metadata;
mod oauth;
mod ops;
mod peer_policy;
mod presence;
mod queries;
mod sfu;
mod state;
mod ws;

// Embed all sql migrations in binary
static MIGRATOR: Migrator = sqlx::migrate!();

#[derive(Parser)]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Subcommand)]
enum Command {
    /// Forwards the media of calls, for the host that starts it
    #[command(hide = true)]
    Sfu,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();

    // Initialize logger - reads RUST_LOG environment variable
    // Examples: RUST_LOG=info, RUST_LOG=debug, RUST_LOG=runelink_server=debug
    // Defaults to info level if RUST_LOG is not set
    env_logger::Builder::from_env(
        env_logger::Env::default().default_filter_or("info"),
    )
    .init();

    if let Some(Command::Sfu) = cli.command {
        return sfu::run().await;
    }

    let config_path = std::env::var("RUNELINK_CONFIG")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|_| std::path::PathBuf::from("config.toml"));
    let host_configs = HostConfig::from_toml_file(&config_path)?;

    if host_configs.len() > 1 {
        log::info!(
            "Cluster mode inferred from config: starting {} hosts",
            host_configs.len()
        );
    } else {
        log::info!("Starting a single host");
    }

    let mut join_set = JoinSet::new();

    for config in host_configs {
        let config = Arc::new(config);
        let db_pool = Arc::new(db::get_pool(&config).await?);

        let (presence, presence_events) = presence::Presence::new();
        let client_ws_manager = ws::ClientWsManager::new(presence.clone());
        let federation_ws_manager = ws::FederationWsManager::new();
        let peer_policy =
            PeerPolicy::for_public_host(config.public_host()).await;
        if peer_policy == PeerPolicy::AnyAddress {
            log::info!(
                "Host {} is private, so it federates with private peers too",
                config.public_host()
            );
        }
        let key_manager = KeyManager::load_or_generate(config.key_dir.clone())?;
        let asset_uploads = AssetUploads::open(&config).map_err(|error| {
            format!(
                "couldn't open the asset directory {:?}: {error}",
                config.asset_dir
            )
        })?;
        let asset_urls = HostUrls::new(&config, &key_manager);
        let asset_storage = config
            .asset_storage
            .open(&config, asset_urls.clone())
            .map_err(|error| format!("couldn't open asset_storage: {error}"))?;
        let (sfu, sfu_events) = sfu::SfuLink::new();
        let calls = calls::Calls::new(sfu.clone());
        let actors = Actors::new(ActorCtx::new(
            db_pool.clone(),
            config.clone(),
            asset_storage.clone(),
            client_ws_manager.clone(),
            federation_ws_manager.clone(),
            calls.clone(),
        ));
        let app_state = AppState {
            config: config.clone(),
            db_pool: db_pool.clone(),
            // Signing keys, app metadata, and files for tools are fetched
            // from their exact URL, never from where it redirects or through
            // a proxy, and only at addresses the peer policy allows. A
            // stalled peer can't hold a request.
            http_client: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .no_proxy()
                .dns_resolver(peer_policy)
                .timeout(std::time::Duration::from_secs(10))
                .build()?,
            peer_policy,
            client_ws_manager,
            federation_ws_manager,
            key_manager,
            asset_storage,
            asset_uploads,
            asset_urls,
            jwks_cache: Arc::new(RwLock::new(HashMap::new())),
            actors,
            presence,
            authorization_codes: AuthorizationCodes::default(),
            calls,
            sfu,
        };
        app_state.federation_ws_manager.set_state(app_state.clone());
        tokio::spawn(presence::run(app_state.clone(), presence_events));
        tokio::spawn(calls::run(app_state.clone(), sfu_events));

        MIGRATOR.run(db_pool.as_ref()).await?;
        log::info!("Migrations are up to date for {}.", config.public_host());

        asset_storage::move_from_disk(&app_state).await?;

        tokio::spawn(auth_service::run_expiry(app_state.clone()));
        tokio::spawn(ops::federation::run_cache_checks(app_state.clone()));
        tokio::spawn(asset_uploads::run_cleanup(app_state.clone()));
        tokio::spawn(ops::profiles::run_cleanup(app_state.clone()));

        let bind_addr = config.bind_addr();
        // Nagle's algorithm can delay a small write while earlier data is
        // unacknowledged, which stalls back-to-back WebSocket frames.
        let listener =
            TcpListener::bind(&bind_addr).await?.tap_io(|tcp_stream| {
                if let Err(error) = tcp_stream.set_nodelay(true) {
                    log::warn!("Failed setting TCP_NODELAY: {error}");
                }
            });
        let local_addr = listener.local_addr()?;
        if let Some(call_addrs) = config.call_addrs {
            tokio::spawn(sfu::run_local(
                app_state.clone(),
                call_addrs,
                mcp::reachable(local_addr),
            ));
        }
        let app = api::router()
            .merge(mcp::router(app_state.clone(), local_addr)?)
            .with_state(app_state);
        let host = config.public_host().clone();

        log::info!("Starting host {host} on {bind_addr}");
        join_set.spawn(async move {
            axum::serve(listener, app)
                .await
                .map_err(|e| format!("host {host} exited with error: {e}"))
        });
    }

    while let Some(join_result) = join_set.join_next().await {
        match join_result {
            Ok(Ok(())) => {}
            Ok(Err(err_msg)) => return Err(err_msg.into()),
            Err(join_err) => {
                return Err(
                    format!("server task join failure: {join_err}").into()
                );
            }
        }
    }

    Ok(())
}
