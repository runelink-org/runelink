use std::collections::HashMap;

use runelink_types::{
    host::Host,
    server::{
        JoinedServer, NewServer, Server, ServerId, ServerMove, ServerPreview,
        ServerRef, ServerVisibility, ServerWithChannels,
    },
    user::UserRef,
    ws::{FederationWsReply, FederationWsRequest},
};

use super::{federation, users};
use crate::{
    auth::{Authorization, Session},
    config::Locality,
    db,
    error::{ApiError, ApiResult},
    queries,
    state::AppState,
};

/// Create a new server and add the creator as admin.
pub async fn create(
    state: &AppState,
    session: &Session,
    new_server: &NewServer,
    target_host: Option<&Host>,
) -> ApiResult<Server> {
    match state.config.target_locality(target_host) {
        Locality::Local => {
            // Get the creator's user identity
            // Since this requires HostAdmin (which requires client auth), these fields are always present
            let user_ref = session.user_ref.clone().ok_or_else(|| {
                ApiError::Internal(
                    "Session missing user identity for server creation".into(),
                )
            })?;
            if state.config.locality(&user_ref.host).is_remote() {
                let user = users::get_by_ref(state, user_ref.clone()).await?;
                state
                    .actors
                    .upsert_remote_user(user, Authorization::host())
                    .await?;
            }
            state
                .actors
                .create_server(
                    new_server.clone(),
                    user_ref,
                    session.authorization(),
                )
                .await
        }
        // The peer's updates for the server and its creator's membership
        // cache them here, and are only accepted because of the pending join.
        Locality::Remote(host) => {
            let user_ref = session.require_user_ref()?;
            let pending_id = queries::memberships::insert_pending_join(
                &*state.db_pool,
                user_ref,
                host,
                None,
            )
            .await?;
            let created = federation::request!(
                state,
                host,
                Some(session),
                FederationWsRequest::ServersCreate(new_server.clone()),
                FederationWsReply::ServersCreate(server) => server
            );
            if matches!(
                created,
                Err(ApiError::AuthError(_) | ApiError::BadRequest(_))
            ) {
                queries::memberships::delete_pending_join(
                    &*state.db_pool,
                    pending_id,
                )
                .await?;
            }
            created
        }
    }
}

/// List a host's discoverable servers (public), marking those that the user, if
/// any, is invited to.
pub async fn get_all(
    state: &AppState,
    session: Option<&Session>,
    target_host: Option<&Host>,
) -> ApiResult<Vec<ServerPreview>> {
    match state.config.target_locality(target_host) {
        Locality::Local => {
            let mut servers = queries::servers::get_discoverable(
                &state.db_pool,
                &state.config,
            )
            .await?;
            let user_ref =
                session.and_then(|session| session.user_ref.as_ref());
            if let Some(user_ref) = user_ref {
                for server in &mut servers {
                    server.invited = server.visibility
                        == ServerVisibility::Private
                        && is_invited(state, server.id, None, user_ref).await?;
                }
            }
            Ok(servers)
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            session,
            FederationWsRequest::ServersGetAll,
            FederationWsReply::ServersGetAll(servers) => servers
        ),
    }
}

/// What anyone may see of a server: nothing, unless it is public or
/// discoverable, they have an invite that would let them join, or they are in
/// it or an admin of this host.
pub async fn get_preview(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
    invite_code: Option<&str>,
) -> ApiResult<ServerPreview> {
    if let Locality::Remote(host) = state.config.locality(&server_ref.host) {
        return federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ServersGetPreview {
                server_id: server_ref.id,
                invite_code: invite_code.map(Into::into),
            },
            FederationWsReply::ServersGetPreview(server) => server
        );
    }
    let server = queries::servers::get_by_id(
        &*state.db_pool,
        &state.config,
        server_ref.id,
    )
    .await?;
    let user_ref = session.require_user_ref()?;
    let invited = server.visibility == ServerVisibility::Private
        && is_invited(state, server_ref.id, invite_code, user_ref).await?;
    let is_visible = server.visibility == ServerVisibility::Public
        || server.discoverable
        || invited
        || queries::memberships::find_role(
            &*state.db_pool,
            server_ref.id,
            user_ref,
        )
        .await?
        .is_some()
        || users::is_host_admin(state, user_ref).await?;
    if !is_visible {
        return Err(ApiError::NotFound);
    }
    Ok(ServerPreview {
        invited,
        ..server.into()
    })
}

/// Whether a user who isn't in a server has an invite that would let them join.
async fn is_invited(
    state: &AppState,
    server_id: ServerId,
    invite_code: Option<&str>,
    user_ref: &UserRef,
) -> ApiResult<bool> {
    let invite = queries::invites::find_admitting(
        &*state.db_pool,
        server_id,
        invite_code,
        user_ref,
    )
    .await?;
    let Some(invite) = invite else {
        return Ok(false);
    };
    let role =
        queries::memberships::find_role(&*state.db_pool, server_id, user_ref)
            .await?;
    if role.is_some() {
        return Ok(false);
    }
    if invite.user_ref.is_none() {
        return Ok(true);
    }
    // Only now, since asking their home host tells it that the server exists.
    let user = users::get_by_ref(state, user_ref.clone()).await?;
    Ok(queries::invites::is_for_account(&invite, user.created_at))
}

/// Get a server by ID.
pub async fn get_by_id(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
) -> ApiResult<Server> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            let server = queries::servers::get_by_id(
                &*state.db_pool,
                &state.config,
                server_ref.id,
            )
            .await?;
            Ok(server)
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ServersGetById {
                server_id: server_ref.id,
            },
            FederationWsReply::ServersGetById(server) => server
        ),
    }
}

/// Get a server with its channels.
pub async fn get_with_channels(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
) -> ApiResult<ServerWithChannels> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            // One snapshot, so the channels always match the server.
            let mut tx = db::begin_snapshot(&state.db_pool).await?;
            let channels = queries::channels::list(
                &mut *tx,
                state.config.public_host(),
                Some(&[server_ref.id]),
            )
            .await?;
            let server = queries::servers::get_by_id(
                &mut *tx,
                &state.config,
                server_ref.id,
            )
            .await?;
            Ok(ServerWithChannels { server, channels })
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ServersGetWithChannels {
                server_id: server_ref.id,
            },
            FederationWsReply::ServersGetWithChannels(server_with_channels) =>
                server_with_channels
        ),
    }
}

/// The servers on a host, this one by default, that the session user is in,
/// with their channels and threads.
pub async fn get_joined(
    state: &AppState,
    session: &Session,
    target_host: Option<&Host>,
) -> ApiResult<Vec<JoinedServer>> {
    let user_ref = session.user_ref.as_ref().ok_or_else(|| {
        ApiError::BadRequest("Only users are in servers".into())
    })?;
    if let Locality::Remote(host) = state.config.target_locality(target_host) {
        return federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ServersGetJoined,
            FederationWsReply::ServersGetJoined(servers) => servers
        );
    }
    let host = state.config.public_host();
    // One snapshot, so the channels and threads always match their servers
    let mut tx = db::begin_snapshot(&state.db_pool).await?;
    let servers =
        queries::servers::list_by_member(&mut *tx, &state.config, user_ref)
            .await?;
    let ids = Vec::from_iter(servers.iter().map(|server| server.id));
    let channels = queries::channels::list(&mut *tx, host, Some(&ids)).await?;
    let threads =
        queries::threads::list_active_by_servers(&mut *tx, host, &ids).await?;
    drop(tx);
    let mut channels_by_server = HashMap::<_, Vec<_>>::new();
    for channel in channels {
        channels_by_server
            .entry(channel.server_id)
            .or_default()
            .push(channel);
    }
    let mut threads_by_server = HashMap::<_, Vec<_>>::new();
    for thread in threads {
        threads_by_server
            .entry(thread.server_id)
            .or_default()
            .push(thread);
    }
    let joined = servers.into_iter().map(|server| JoinedServer {
        channels: channels_by_server.remove(&server.id).unwrap_or_default(),
        threads: threads_by_server.remove(&server.id).unwrap_or_default(),
        server,
    });
    Ok(joined.collect())
}

/// Delete a server by ID.
pub async fn delete(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
) -> ApiResult<()> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            state
                .actors
                .delete_server(server_ref.id, session.authorization())
                .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ServersDelete {
                server_id: server_ref.id,
            },
            FederationWsReply::ServersDelete => ()
        ),
    }
}

/// Move a server among those the session's user is in, which their home host
/// keeps in order. Returns them in their new order.
pub async fn move_server(
    state: &AppState,
    session: &Session,
    server_ref: ServerRef,
    server_move: ServerMove,
) -> ApiResult<Vec<ServerRef>> {
    let user_ref = session.user_ref.clone().ok_or_else(|| {
        ApiError::AuthError("The order of servers belongs to a user".into())
    })?;
    state
        .actors
        .move_server(user_ref, server_ref, server_move, session.authorization())
        .await
}

/// Auth requirements for server operations.
pub mod auth {
    use super::*;
    use crate::auth::Requirement as Req;

    /// Anyone may look up a public server and who is in it, and only its
    /// members a private one, which others can't tell from a missing one.
    async fn look_up_base(
        state: &AppState,
        server_ref: &ServerRef,
    ) -> ApiResult<Req> {
        if state.config.locality(&server_ref.host).is_remote() {
            return Ok(Req::Always);
        }
        let server = queries::servers::get_by_id(
            &*state.db_pool,
            &state.config,
            server_ref.id,
        )
        .await;
        match server {
            Ok(server) if server.visibility == ServerVisibility::Public => {
                Ok(Req::Always)
            }
            Ok(_) | Err(ApiError::NotFound) => {
                Ok(Req::ServerMember(server_ref.clone()))
            }
            Err(error) => Err(error),
        }
    }

    pub async fn look_up(
        state: &AppState,
        server_ref: &ServerRef,
    ) -> ApiResult<Req> {
        Ok(look_up_base(state, server_ref)
            .await?
            .or_admin()
            .client_only())
    }

    /// Users order the servers they are in, which the move checks.
    pub fn move_server() -> Req {
        Req::Client
    }

    pub fn get_preview() -> Req {
        Req::Client
    }

    /// Changing a server, its invites, or its bans, or listing the latter
    /// two.
    pub fn manage(server_ref: &ServerRef) -> Req {
        Req::ServerAdmin(server_ref.clone())
            .or_admin()
            .client_only()
    }

    pub fn create() -> Req {
        // TODO: add rate limiting or something
        Req::Always.or_admin().client_only()
    }

    pub fn get_with_channels(server_ref: &ServerRef) -> Req {
        Req::ServerMember(server_ref.clone())
            .or_admin()
            .client_only()
    }

    /// Users get the servers they are in, which the query finds.
    pub fn get_joined() -> Req {
        Req::Client
    }

    pub fn delete(server_ref: &ServerRef) -> Req {
        Req::ServerAdmin(server_ref.clone())
            .or_admin()
            .client_only()
    }

    pub mod federated {
        use super::*;

        pub async fn look_up(
            state: &AppState,
            server_ref: &ServerRef,
        ) -> ApiResult<Req> {
            Ok(look_up_base(state, server_ref).await?.federated_only())
        }

        pub fn get_preview() -> Req {
            Req::Federation
        }

        /// Hosts ask on behalf of their users.
        pub fn get_joined() -> Req {
            Req::Federation
        }

        pub fn manage(server_ref: ServerRef) -> Req {
            Req::ServerAdmin(server_ref).federated_only()
        }

        pub fn create() -> Req {
            // TODO: see above
            Req::Always.federated_only()
        }

        pub fn get_with_channels(server_ref: ServerRef) -> Req {
            Req::ServerMember(server_ref).federated_only()
        }

        pub fn delete(server_ref: ServerRef) -> Req {
            Req::ServerAdmin(server_ref).federated_only()
        }
    }
}

pub async fn update(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
    server_update: &runelink_types::server::ServerUpdate,
) -> ApiResult<Server> {
    if let Locality::Remote(host) = state.config.locality(&server_ref.host) {
        return federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ServersUpdate {
                server_id: server_ref.id,
                server_update: server_update.clone(),
            },
            FederationWsReply::ServersUpdate(server) => server
        );
    }
    state
        .actors
        .update_server(
            server_ref.id,
            server_update.clone(),
            session.authorization(),
        )
        .await
}
