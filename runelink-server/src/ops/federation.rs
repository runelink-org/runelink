use std::time::Duration;

use runelink_types::{
    cached_state::{CachedState, CachedUser},
    host::Host,
    user::UserRef,
    ws::{FederationWsReply, FederationWsRequest, FederationWsUpdate},
};
use sqlx::PgConnection;
use url::Url;

use crate::{
    auth::{Session, check_allowed},
    error::{ApiError, ApiResult},
    queries::{self, cached_state::Cacheable},
    state::AppState,
    ws::error::FederationRequestError,
};

// Leave room for the peer's database acquisition timeout and query execution.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

// A host that is up answers a ping right away.
const PING_TIMEOUT: Duration = Duration::from_millis(1500);

// Soon after starting, for hosts that never run a whole interval.
const FIRST_CACHE_CHECK: Duration = Duration::from_secs(30);
// Twice within the day that a join whose update was missed is accepted for.
const CACHE_CHECK_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);

// Of these, a message takes up to about 8 MiB, and may have 16 MiB.
const MAX_LISTED: usize = 50_000;

/// Regularly checks what this host has cached with the hosts it is from, for
/// what it missed or failed to apply. Hosts do so on connecting too, so this
/// connects to those without a connection.
pub async fn run_cache_checks(state: AppState) {
    tokio::time::sleep(FIRST_CACHE_CHECK).await;
    loop {
        match queries::servers::get_cached_hosts(&*state.db_pool, &state.config)
            .await
        {
            Ok(hosts) => {
                for host in hosts {
                    if let Err(error) = check_cached(&state, &host).await {
                        log::warn!(
                            "Failed to check what is cached from {host}: {error}"
                        );
                    }
                }
            }
            Err(error) => {
                log::warn!("Failed to check cached users and servers: {error}");
            }
        }
        tokio::time::sleep(CACHE_CHECK_INTERVAL).await;
    }
}

async fn check_cached(state: &AppState, host: &Host) -> ApiResult<()> {
    let manager = &state.federation_ws_manager;
    if !manager.is_connected(host).await {
        manager.ensure_connection(state, host).await;
        return Ok(());
    }
    let mut db = state.db_pool.acquire().await?;
    let updates = list_cached(&mut db, host).await?;
    drop(db);
    for update in updates {
        manager.send_update_if_connected(host, update).await;
    }
    Ok(())
}

/// The updates that list what this host has cached from `host`.
pub async fn list_cached(
    conn: &mut PgConnection,
    host: &Host,
) -> ApiResult<Vec<FederationWsUpdate>> {
    let users = queries::cached_state::get_users(&mut *conn, host).await?;
    let mut updates: Vec<_> = users
        .chunks(MAX_LISTED)
        .map(|users| FederationWsUpdate::CachedUsersListed(users.to_vec()))
        .collect();
    let cached = queries::cached_state::get(conn, host).await?;
    let count = cached.servers.len()
        + cached.server_members.len()
        + cached.dm_channels.len()
        + cached.dm_members.len();
    // Only a whole list tells what this host lacks.
    if count > MAX_LISTED {
        log::warn!(
            "Not checking the {count} servers, DMs and memberships cached from {host}, which are too many for a message"
        );
    } else {
        updates.push(FederationWsUpdate::CachedStateListed(cached));
    }
    Ok(updates)
}

/// Send `peer` the updates for its cached users that are newer here.
pub async fn send_newer_users(
    state: &AppState,
    peer: &Host,
    cached: &[CachedUser],
) -> ApiResult<()> {
    let mut db = state.db_pool.acquire().await?;
    let host = state.config.public_host();
    let newer =
        queries::cached_state::find_newer_users(&mut db, host, cached).await?;
    send_resources(state, &mut db, peer, newer).await
}

/// Send `peer` the updates for what else is newer here than what it has cached.
pub async fn send_newer(
    state: &AppState,
    peer: &Host,
    cached: &CachedState,
) -> ApiResult<()> {
    let mut db = state.db_pool.acquire().await?;
    let newer =
        queries::cached_state::find_newer(&mut db, peer, cached).await?;
    send_resources(state, &mut db, peer, newer).await?;
    let latest = queries::cached_state::find_later_dm_messages(
        &mut db,
        peer,
        &cached.dm_channels,
    )
    .await?;
    drop(db);
    if !latest.is_empty() {
        // After the DM channels that they are in
        state
            .federation_ws_manager
            .send_update_if_connected(
                peer,
                FederationWsUpdate::LatestDmMessagesListed(latest),
            )
            .await;
    }
    Ok(())
}

/// Send `peer` the updates for the resources, until it has no connection.
async fn send_resources(
    state: &AppState,
    db: &mut PgConnection,
    peer: &Host,
    resources: Vec<Cacheable>,
) -> ApiResult<()> {
    if !resources.is_empty() {
        log::info!("Sending {} updates that {peer} lacks", resources.len());
    }
    for resource in resources {
        let update = get_update(state, db, peer, resource);
        if !state
            .federation_ws_manager
            .send_current(peer, update)
            .await?
        {
            break;
        }
    }
    Ok(())
}

/// The update that tells `peer` of a resource as it is now.
async fn get_update(
    state: &AppState,
    db: &mut PgConnection,
    peer: &Host,
    resource: Cacheable,
) -> ApiResult<FederationWsUpdate> {
    let config = &state.config;
    let host = config.public_host();
    Ok(match resource {
        Cacheable::User(name) => {
            let user_ref = UserRef::new(name, host.clone());
            // Peers can't look them up either
            check_allowed(config, &user_ref).map_err(|_| ApiError::NotFound)?;
            FederationWsUpdate::RemoteUserUpserted(
                queries::users::get_by_ref(db, user_ref).await?,
            )
        }
        Cacheable::Server(server_id) => FederationWsUpdate::ServerUpserted(
            queries::servers::get_by_id(db, config, server_id).await?,
        ),
        Cacheable::ServerMember(server_id, name) => {
            let user_ref = UserRef::new(name, peer.clone());
            FederationWsUpdate::MembershipUpserted(
                queries::memberships::get_full_membership(
                    db, config, server_id, &user_ref,
                )
                .await?,
            )
        }
        Cacheable::DmChannel(dm_channel_id) => {
            FederationWsUpdate::DmChannelUpserted(
                queries::dm_channels::get_by_id(db, host, dm_channel_id)
                    .await?,
            )
        }
        Cacheable::DmMember(dm_channel_id, name) => {
            let user_ref = UserRef::new(name, peer.clone());
            FederationWsUpdate::DmMembershipUpserted(
                queries::dm_channels::get_full_membership(
                    db,
                    config,
                    dm_channel_id,
                    &user_ref,
                )
                .await?,
            )
        }
    })
}

/// Send a request to a peer host and take the value out of the reply it
/// expects, on behalf of the session's user if there is a session:
///
/// ```ignore
/// federation::request!(
///     state,
///     host,
///     Some(session),
///     FederationWsRequest::ServersDelete { server_id },
///     FederationWsReply::ServersDelete => ()
/// )
/// ```
macro_rules! request {
    (
        $state:expr,
        $host:expr,
        $session:expr,
        $request:expr,
        $reply:pat => $value:expr $(,)?
    ) => {{
        let host = $host;
        match $crate::ops::federation::send($state, host, $session, $request)
            .await
        {
            Ok($reply) => Ok($value),
            Ok(_) => Err($crate::error::ApiError::Internal(format!(
                "Unexpected federation reply from {host}, expected {}",
                stringify!($reply)
            ))),
            Err(error) => Err(error),
        }
    }};
}
pub(super) use request;

/// Send a request to a peer host, which may only reply with its own
/// resources. Use [`request!`] to take the expected reply.
pub(super) async fn send(
    state: &AppState,
    host: &Host,
    session: Option<&Session>,
    request: FederationWsRequest,
) -> ApiResult<FederationWsReply> {
    if !state.config.allows_peer(host) {
        return Err(ApiError::BadRequest(format!(
            "This host isn't allowed to connect to {host}"
        )));
    }
    let delegated_user = match session {
        Some(session) => {
            let user_ref = session.user_ref.clone().ok_or_else(|| {
                ApiError::Internal(
                    "User reference required for federated requests".into(),
                )
            })?;
            Some(
                queries::users::get_by_ref(&*state.db_pool, user_ref)
                    .await?
                    .into(),
            )
        }
        None => None,
    };
    let request_future =
        Box::pin(state.federation_ws_manager.send_request_to_host(
            state,
            host,
            delegated_user,
            request,
            REQUEST_TIMEOUT,
        ));
    let reply = match request_future.await {
        Ok(reply) => reply,
        Err(FederationRequestError::HostUnavailable { .. })
            if answers_over_other_scheme(state, host).await =>
        {
            log::debug!("{host} is only reachable over the other scheme");
            return Err(scheme_mismatch(state, host));
        }
        Err(error) => return Err(error.into_api_error(host)),
    };
    if !reply.is_owned_by(host) {
        return Err(ApiError::Internal(format!(
            "{host} replied with resources of another host"
        )));
    }
    Ok(reply)
}

/// Whether `host` is a Runelink host on the other scheme. Hosts only federate
/// with hosts of the same scheme (HTTPS or plain HTTP), so this explains why
/// it can't be reached.
async fn answers_over_other_scheme(state: &AppState, host: &Host) -> bool {
    let url = format!("{}/ping", host.api_url(!state.config.secure));
    let Ok(url) = Url::parse(&url) else {
        return false;
    };
    // The HTTP client's resolver checks host names, but not literal IPs.
    if !state.peer_policy.allows_literal(&url) {
        return false;
    }
    let Ok(response) = state
        .http_client
        .get(url)
        .timeout(PING_TIMEOUT)
        .send()
        .await
    else {
        return false;
    };
    response.status().is_success()
        && response.text().await.is_ok_and(|body| body == "pong")
}

fn scheme_mismatch(state: &AppState, host: &Host) -> ApiError {
    let local_host = state.config.public_host();
    let (secure, insecure) = if state.config.secure {
        (local_host, host)
    } else {
        (host, local_host)
    };
    ApiError::BadRequest(format!(
        "{secure} is a secure (HTTPS) host and {insecure} isn't, so they can't connect to each other."
    ))
}
