use std::time::Duration;

use runelink_types::{
    host::Host,
    ws::{FederationWsReply, FederationWsRequest},
};

use crate::{
    auth::Session,
    error::{ApiError, ApiResult},
    queries,
    state::AppState,
    ws::error::FederationRequestError,
};

// Leave room for the peer's database acquisition timeout and query execution.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

// A host that is up answers a ping right away.
const PING_TIMEOUT: Duration = Duration::from_millis(1500);

// Soon after starting, for hosts that never run a whole interval.
const FIRST_CACHE_CHECK: Duration = Duration::from_secs(60);
const CACHE_CHECK_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

/// Regularly connects to the hosts whose users and servers this host has
/// cached, since hosts tell each other on connecting which are gone.
pub async fn run_cache_checks(state: AppState) {
    tokio::time::sleep(FIRST_CACHE_CHECK).await;
    loop {
        match queries::servers::get_cached_hosts(&*state.db_pool, &state.config)
            .await
        {
            Ok(hosts) => {
                for host in hosts {
                    state
                        .federation_ws_manager
                        .ensure_connection(&state, &host)
                        .await;
                }
            }
            Err(error) => {
                log::warn!("Failed to check cached users and servers: {error}");
            }
        }
        tokio::time::sleep(CACHE_CHECK_INTERVAL).await;
    }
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
    // The HTTP client's resolver checks host names, but not literal IPs.
    if !state.peer_policy.allows_literal(host) {
        return false;
    }
    let url = format!("{}/ping", host.api_url(!state.config.secure));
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
