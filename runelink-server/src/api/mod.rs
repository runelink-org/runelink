use crate::{
    auth::{Principal, Requirement, Session, authorize},
    error::ApiResult,
    state::AppState,
    ws,
};
use axum::{
    Router,
    http::HeaderMap,
    middleware,
    routing::{delete, get, post},
};
use tower_http::cors::{self, CorsLayer};

mod apps;
mod assets;
mod auth;
mod bans;
mod capabilities;
mod channels;
mod dm_channels;
mod invites;
mod logins;
mod memberships;
mod messages;
mod oauth;
mod profiles;
mod reactions;
mod read_positions;
mod servers;
mod threads;
mod users;

async fn authorize_client(
    state: &AppState,
    headers: &HeaderMap,
    requirement: Requirement,
) -> ApiResult<Session> {
    authorize(
        state,
        Principal::from_client_headers(headers, state).await?,
        requirement,
    )
    .await
}

/// Clients authenticate with tokens rather than cookies, so any page may use a
/// host.
pub fn cors() -> CorsLayer {
    CorsLayer::new()
        .allow_origin(cors::Any)
        .allow_methods(cors::Any)
        .allow_headers(cors::Any)
}

/// Creates a router for all API endpoints.
pub fn router() -> Router<AppState> {
    Router::new()
        // Mount auth router (includes OIDC discovery and auth endpoints)
        .merge(auth::router())
        .route("/.well-known/runelink", get(capabilities::discovery))
        .route(
            "/.well-known/oauth-authorization-server",
            get(oauth::metadata),
        )
        .route("/oauth/authorize", get(oauth::authorize))
        .route("/oauth/token", post(oauth::token))
        // Mount websocket routers
        .route("/ws/client", get(ws::client_ws))
        .route("/ws/federation", get(ws::federation_ws))
        // API routes
        .route("/ping", get(ping))
        .route("/logins", get(logins::get_all))
        .route("/logins/api_tokens", post(logins::create_api_token))
        .route(
            "/logins/api_tokens/{id}",
            axum::routing::patch(logins::update_api_token),
        )
        .route("/logins/password", post(logins::create_password))
        .route("/logins/{id}", delete(logins::delete))
        .route("/sessions", get(logins::get_sessions))
        .route("/sessions/{id}", delete(logins::delete_session))
        .route(
            "/linked_accounts",
            get(logins::get_linked_accounts)
                .post(logins::create_linked_account),
        )
        .route(
            "/linked_accounts/sessions",
            post(logins::log_in_linked_account),
        )
        .route(
            "/apps/authorizations/preview",
            post(apps::preview_authorization),
        )
        .route("/apps/authorizations", post(apps::authorize))
        .route("/users", get(users::get_all).post(users::create))
        .route(
            "/users/{host}/{name}",
            get(users::get_by_ref)
                .patch(users::update)
                .delete(users::delete),
        )
        .route(
            "/users/{host}/{name}/asset_limits",
            get(assets::get_user_limits).patch(assets::update_user_limits),
        )
        .route(
            "/users/{host}/{name}/servers",
            get(memberships::get_by_user),
        )
        .route(
            "/users/{host}/{name}/dm_channels",
            get(dm_channels::get_by_user),
        )
        .route(
            "/messages/{host}/{id}",
            get(messages::get_by_id)
                .delete(messages::delete)
                .patch(messages::update),
        )
        .route("/messages/{host}/{id}/read", post(read_positions::set))
        .route(
            "/messages/{host}/{id}/read_mark",
            post(read_positions::mark),
        )
        .route(
            "/messages/{host}/{id}/reactions/{emoji}",
            get(reactions::get_users)
                .put(reactions::create)
                .delete(reactions::delete),
        )
        .route("/read_positions", get(read_positions::get_all))
        .route(
            "/text_channels/{host}/{id}/messages",
            get(messages::get_by_text_channel).post(messages::create),
        )
        .route("/text_channels/{host}/{id}/assets", post(assets::create))
        .route(
            "/text_channels/{host}/{id}/asset_limits",
            get(assets::get_store_limits).patch(assets::update_store_limits),
        )
        .route("/assets/{host}/urls", post(assets::get_urls))
        .route("/assets/{host}/{id}", delete(assets::delete))
        .route("/assets/{host}/{id}/complete", post(assets::complete))
        .route(
            "/text_channels/{host}/{id}/read_position",
            get(read_positions::get_by_text_channel),
        )
        .route("/channels", get(channels::get_all))
        .route(
            "/channels/{host}/{id}",
            get(channels::get_by_id)
                .delete(channels::delete)
                .patch(channels::update),
        )
        .route("/channels/{host}/{id}/move", post(channels::move_channel))
        .route(
            "/channels/{host}/{id}/document",
            get(channels::get_document).patch(channels::update_document),
        )
        .route(
            "/channels/{host}/{id}/threads",
            get(threads::get_by_channel).post(threads::create),
        )
        .route(
            "/threads/{host}/{id}",
            get(threads::get_by_id)
                .delete(threads::delete)
                .patch(threads::update),
        )
        .route("/threads/{host}/{id}/join", post(threads::join))
        .route("/threads/{host}/{id}/leave", post(threads::leave))
        .route("/dm_channels", post(dm_channels::create))
        .route(
            "/dm_channels/{host}/{id}",
            get(dm_channels::get_by_id).patch(dm_channels::update),
        )
        .route(
            "/dm_channels/{host}/{id}/users",
            get(dm_channels::get_members).post(dm_channels::create_membership),
        )
        .route(
            "/dm_channels/{host}/{id}/users/{user_host}/{name}",
            axum::routing::patch(dm_channels::update_membership)
                .delete(dm_channels::delete_membership),
        )
        .route("/servers", get(servers::get_all).post(servers::create))
        .route("/servers/joined", get(servers::get_joined))
        .route(
            "/servers/{host}/{id}",
            get(servers::get_by_id)
                .delete(servers::delete)
                .patch(servers::update),
        )
        .route(
            "/servers/{host}/{id}/channels",
            get(channels::get_by_server).post(channels::create),
        )
        .route("/servers/{host}/{id}/threads", get(threads::get_by_server))
        .route(
            "/servers/{host}/{id}/with_channels",
            get(servers::get_with_channels),
        )
        .route(
            "/servers/{host}/{id}/users",
            get(memberships::get_members_by_server).post(memberships::create),
        )
        .route(
            "/servers/{host}/{id}/users/{user_host}/{name}",
            get(memberships::get_by_user_and_server)
                .patch(memberships::update)
                .delete(memberships::delete),
        )
        .route(
            "/servers/{host}/{id}/users/{user_host}/{name}/profile",
            axum::routing::patch(memberships::update_profile),
        )
        .route(
            "/servers/{host}/{id}/profiles",
            post(profiles::create_in_server),
        )
        .route(
            "/dm_channels/{host}/{id}/profiles",
            post(profiles::create_in_dm_channel),
        )
        .route(
            "/profiles/{host}/{id}",
            get(profiles::get_by_ref).patch(profiles::update),
        )
        .route("/servers/{host}/{id}/move", post(servers::move_server))
        .route("/servers/{host}/{id}/preview", get(servers::get_preview))
        .route(
            "/servers/{host}/{id}/invites",
            get(invites::get_by_server).post(invites::create),
        )
        .route(
            "/servers/{host}/{id}/invites/{invite_code}",
            axum::routing::patch(invites::update),
        )
        .route(
            "/servers/{host}/{id}/invites/{invite_code}/revoke",
            post(invites::revoke),
        )
        .route(
            "/servers/{host}/{id}/bans",
            get(bans::get_by_server).post(bans::create),
        )
        .route(
            "/servers/{host}/{id}/bans/{banned_host}",
            axum::routing::delete(bans::delete),
        )
        .route_layer(middleware::from_fn(capabilities::require_capability))
        // Signed URLs, which don't depend on what serves them
        .route(
            "/asset_files/{token}",
            get(assets::download).put(assets::upload),
        )
        .layer(cors())
}

pub async fn ping() -> &'static str {
    "pong"
}
