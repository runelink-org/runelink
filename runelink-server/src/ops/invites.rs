use runelink_types::{
    invite::{NewServerInvite, ServerInvite, ServerInviteUpdate},
    server::ServerRef,
    ws::{FederationWsReply, FederationWsRequest},
};

use super::{federation, users};
use crate::{
    auth::Session,
    config::Locality,
    error::{ApiError, ApiResult},
    queries,
    state::AppState,
};

/// Create an invite. If it is for a user, they must exist.
pub async fn create(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
    new_invite: NewServerInvite,
) -> ApiResult<ServerInvite> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            if let Some(user_ref) = &new_invite.user_ref {
                users::get_by_ref(state, user_ref.clone()).await.map_err(
                    |error| match error {
                        ApiError::NotFound => ApiError::BadRequest(format!(
                            "{user_ref} doesn't exist"
                        )),
                        error => error,
                    },
                )?;
            }
            state
                .actors
                .create_invite(
                    server_ref.id,
                    new_invite,
                    session.require_user_ref()?.clone(),
                    session.authorization(),
                )
                .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::InvitesCreate {
                server_id: server_ref.id,
                new_invite,
            },
            FederationWsReply::InvitesCreate(invite) => invite
        ),
    }
}

/// A server's invites, newest first. Those that were revoked or have no uses
/// left are only for auditing, so they are left out unless `include_spent`.
pub async fn get_by_server(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
    include_spent: bool,
) -> ApiResult<Vec<ServerInvite>> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            let mut invites = queries::invites::get(
                &*state.db_pool,
                server_ref.id,
                None,
                None,
            )
            .await?;
            invites.retain(|invite| include_spent || !invite.is_spent());
            Ok(invites)
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::InvitesGetByServer {
                server_id: server_ref.id,
                include_spent,
            },
            FederationWsReply::InvitesGetByServer(invites) => invites
        ),
    }
}

pub async fn update(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
    invite_code: String,
    invite_update: ServerInviteUpdate,
) -> ApiResult<ServerInvite> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            state
                .actors
                .update_invite(
                    server_ref.id,
                    invite_code,
                    invite_update,
                    session.authorization(),
                )
                .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::InvitesUpdate {
                server_id: server_ref.id,
                invite_code,
                invite_update,
            },
            FederationWsReply::InvitesUpdate(invite) => invite
        ),
    }
}

/// Stop an invite from working for good. People who joined with it stay.
pub async fn revoke(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
    invite_code: String,
) -> ApiResult<ServerInvite> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            state
                .actors
                .revoke_invite(
                    server_ref.id,
                    invite_code,
                    session.authorization(),
                )
                .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::InvitesRevoke {
                server_id: server_ref.id,
                invite_code,
            },
            FederationWsReply::InvitesRevoke(invite) => invite
        ),
    }
}
