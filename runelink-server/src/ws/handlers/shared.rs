use runelink_types::UserRef;

use crate::{
    admission,
    auth::{Principal, Requirement, Session, authorize},
    bearer_auth::{ClientAuth, FederationAuth},
    error::{ApiError, ApiResult},
    ids::ConnId,
    state::AppState,
};

pub(super) async fn require_login(
    state: &AppState,
    conn_id: ConnId,
) -> ApiResult<ClientAuth> {
    state
        .client_ws_manager
        .authenticated(conn_id)
        .await
        .ok_or_else(|| {
            ApiError::Unauthenticated("This connection isn't logged in".into())
        })
}

pub(super) async fn authorize_client(
    state: &AppState,
    conn_id: ConnId,
    requirement: Requirement,
) -> ApiResult<Session> {
    let auth = require_login(state, conn_id).await?;
    // Only now, since a later request may log in as another user
    if super::IS_READ.try_get().unwrap_or(false) {
        admission::admit();
    }

    authorize(state, Principal::Client(auth), requirement).await
}

pub(super) async fn authorize_federation(
    state: &AppState,
    conn_id: ConnId,
    delegated_user_ref: Option<UserRef>,
    requirement: Requirement,
) -> ApiResult<Session> {
    let host = state
        .federation_ws_manager
        .authenticated_host(conn_id)
        .await
        .ok_or_else(|| {
            ApiError::Unauthenticated(
                "This connection isn't authenticated".into(),
            )
        })?;
    let auth = FederationAuth::new(host, delegated_user_ref)?;
    authorize(state, Principal::Federation(auth), requirement).await
}
