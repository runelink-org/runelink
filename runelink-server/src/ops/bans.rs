use runelink_types::{
    ban::{ServerBan, ServerBanTarget},
    server::ServerRef,
    ws::{FederationWsReply, FederationWsRequest},
};

use super::federation;
use crate::{
    auth::Session, config::Locality, error::ApiResult, queries, state::AppState,
};

/// Keep a user or host out of a server, removing those already in it.
pub async fn create(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
    target: ServerBanTarget,
) -> ApiResult<ServerBan> {
    if let Locality::Remote(host) = state.config.locality(&server_ref.host) {
        return federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::BansCreate {
                server_id: server_ref.id,
                target,
            },
            FederationWsReply::BansCreate(ban) => ban
        );
    }
    let (ban, removed) = state
        .actors
        .create_ban(
            server_ref.id,
            target,
            session.require_user_ref()?.clone(),
            session.authorization(),
        )
        .await?;
    for user_ref in removed {
        state.presence.left(user_ref);
    }
    Ok(ban)
}

pub async fn get_by_server(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
) -> ApiResult<Vec<ServerBan>> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            queries::bans::get_by_server(&*state.db_pool, server_ref.id).await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::BansGetByServer {
                server_id: server_ref.id,
            },
            FederationWsReply::BansGetByServer(bans) => bans
        ),
    }
}

pub async fn delete(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
    target: ServerBanTarget,
) -> ApiResult<()> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            state
                .actors
                .delete_ban(server_ref.id, target, session.authorization())
                .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::BansDelete {
                server_id: server_ref.id,
                target,
            },
            FederationWsReply::BansDelete => ()
        ),
    }
}
