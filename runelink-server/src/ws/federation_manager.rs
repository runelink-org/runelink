#![allow(dead_code)]

use std::{
    collections::{BTreeSet, HashMap},
    fmt,
    future::Future,
    pin::Pin,
    sync::{Arc, Mutex as StdMutex, OnceLock},
    time::Duration as StdDuration,
};

use futures_util::{
    FutureExt,
    future::{BoxFuture, Shared},
};
use jsonwebtoken::{Algorithm, Header};
use log::{debug, info, warn};
use runelink_types::{
    FederationClaims,
    capability::{
        Capability, CapabilityHello, NegotiatedCapabilities,
        VersionedCapability, preferred_version, supported_capabilities,
        versions::NEGOTIATION_VERSION,
    },
    host::Host,
    ids::{EventId, RequestId},
    user::UserAccount,
    ws::{
        FederationWsEnvelope, FederationWsReply, FederationWsRequest,
        FederationWsUpdate, WsError,
    },
};
use time::Duration;
use tokio::{
    net::TcpStream,
    sync::{Mutex, Notify, OwnedMutexGuard, mpsc, oneshot},
};
use tokio_tungstenite::{
    client_async_tls_with_config, tungstenite::client::IntoClientRequest,
};

use super::{
    error::{FederationRequestError, FederationRequestResult},
    pools::{FederationWsPool, HostSend},
    socket_loops::{
        FederationIncomingEvent, FederationSocket, HELLO_TIMEOUT,
        federation_socket_loop,
    },
};
use crate::{
    capabilities::federation_websocket,
    error::{ApiError, ApiResult},
    ids::ConnId,
    ops, queries,
    state::AppState,
};

type PendingFederationReplySender =
    oneshot::Sender<Result<FederationWsReply, WsError>>;

/// The updates that keep a request's result cached, here or, for DM
/// memberships cached on a member's home host, there. Only the owning host's
/// updates write these caches, so a request is refused unless both hosts
/// support them.
fn cached_by(request: &FederationWsRequest) -> &'static [Capability] {
    match request {
        FederationWsRequest::ServersCreate(_) => {
            &[Capability::ServersEvents, Capability::MembershipsEvents]
        }
        FederationWsRequest::ServersUpdate { .. }
        | FederationWsRequest::ServersDelete { .. } => {
            &[Capability::ServersEvents]
        }
        FederationWsRequest::MembershipsCreate { .. }
        | FederationWsRequest::MembershipsUpdate { .. }
        | FederationWsRequest::MembershipsUpdateProfile { .. }
        | FederationWsRequest::MembershipsDelete { .. }
        | FederationWsRequest::BansCreate { .. } => {
            &[Capability::MembershipsEvents]
        }
        FederationWsRequest::DmChannelsCreate(_)
        | FederationWsRequest::DmMembershipsCache(_) => &[
            Capability::DmChannelsEvents,
            Capability::DmMembershipsEvents,
        ],
        FederationWsRequest::DmChannelsUpdate { .. } => {
            &[Capability::DmChannelsEvents]
        }
        FederationWsRequest::DmMembershipsCreate { .. }
        | FederationWsRequest::DmMembershipsUpdate { .. }
        | FederationWsRequest::DmMembershipsDelete { .. } => {
            &[Capability::DmMembershipsEvents]
        }
        _ => &[],
    }
}

/// A line for each host that requests are being sent to.
#[derive(Clone, Default)]
struct Lines(Arc<StdMutex<HashMap<Host, Arc<Mutex<()>>>>>);

impl Lines {
    /// Gets in line right away, returning a future that resolves once those
    /// ahead have had their turns.
    fn join(&self, host: &Host) -> impl Future<Output = Turn> + use<> {
        let mut lines = self.0.lock().unwrap();
        // Hosts nobody is in line for any more
        lines.retain(|_, line| Arc::strong_count(line) > 1);
        let line = lines.entry(host.clone()).or_default().clone();
        // The lock is fair, and polling it takes a place in it.
        let mut turn = Box::pin(line.lock_owned());
        let ready = (&mut turn).now_or_never();
        async move {
            match ready {
                Some(turn) => turn,
                None => turn.await,
            }
        }
    }
}

type Turn = OwnedMutexGuard<()>;

/// High-level manager for federation websocket connections.
///
/// This manager combines connection-pool responsibilities with request/reply
/// correlation so callers can send typed requests/updates without constructing
/// websocket envelopes directly.
#[derive(Clone)]
pub struct FederationWsManager {
    pool: FederationWsPool,
    pending: Arc<Mutex<HashMap<RequestId, PendingFederationReplySender>>>,
    /// Connection attempts in progress, by host. Concurrent requests to a
    /// host share one attempt, since each new connection would take over
    /// sending to that host, and messages sent before and after a switch can
    /// arrive out of order.
    connecting: Arc<Mutex<HashMap<Host, Shared<BoxFuture<'static, ()>>>>>,
    /// Notified when a host connects, which may be to this one while an
    /// attempt to connect to it is in progress.
    connected: Arc<Notify>,
    /// Updates waiting for a connection to their host, and the responses sent
    /// after them, by host, in order. Every message to a host is queued on a
    /// connection, and every connection authenticated, under this lock, so
    /// that a new connection is given the waiting messages before any others.
    /// It is never held across a connection attempt.
    waiting: Arc<Mutex<HashMap<Host, Vec<FederationWsEnvelope>>>>,
    lines: Lines,
    /// This host's state, for connecting to the hosts updates are sent to.
    state: Arc<OnceLock<AppState>>,
}

impl fmt::Debug for FederationWsManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The state holds this manager.
        f.debug_struct("FederationWsManager")
            .field("pool", &self.pool)
            .finish_non_exhaustive()
    }
}

impl Default for FederationWsManager {
    fn default() -> Self {
        Self::new()
    }
}

impl FederationWsManager {
    /// Creates a new federation websocket manager.
    pub fn new() -> Self {
        let pool = FederationWsPool::new();
        Self {
            pool,
            pending: Arc::new(Mutex::new(HashMap::new())),
            connecting: Arc::default(),
            connected: Arc::default(),
            waiting: Arc::default(),
            lines: Lines::default(),
            state: Arc::default(),
        }
    }

    /// Sets this host's state, so that updates can connect to their hosts.
    pub fn set_state(&self, state: AppState) {
        assert!(self.state.set(state).is_ok(), "state set twice");
    }

    /// Adds an authenticated connection with a host, and sends the host its
    /// users that this host knows, with the servers and DM channels they are
    /// in, then the versions of what this host has cached from it, and then the
    /// messages waiting for a connection to it. If this errs, the socket must
    /// be closed. Without the lists of members, the host could pass on updates
    /// to users who were removed.
    pub async fn add_connection(
        &self,
        host: Host,
        sender: mpsc::UnboundedSender<FederationWsEnvelope>,
        capabilities: NegotiatedCapabilities,
    ) -> ApiResult<ConnId> {
        // Taken before the lock, so that the lock never waits for one
        let mut db = match self.state.get() {
            Some(state) => Some(state.db_pool.acquire().await?),
            None => None,
        };
        let cached = match &mut db {
            Some(db) => ops::federation::list_cached(db, &host).await?,
            None => Vec::new(),
        };
        let mut messages = Vec::new();
        let mut waiting = self.waiting.lock().await;
        // Read under the lock, so that the updates for any later changes are
        // sent after it
        if let Some(db) = &mut db {
            let server_members =
                queries::memberships::get_local_members_from(&mut **db, &host)
                    .await?;
            let dm_members =
                queries::dm_channels::get_local_members_from(&mut **db, &host)
                    .await?;
            let members = [
                FederationWsUpdate::ServerMembersListed(server_members),
                FederationWsUpdate::DmMembersListed(dm_members),
            ];
            for update in members.into_iter().chain(cached) {
                messages.push(FederationWsEnvelope::Update {
                    event_id: EventId::new(),
                    update,
                });
            }
        }
        let conn_id = self
            .pool
            .add_connection(host.clone(), sender, capabilities)
            .await;
        messages.extend(waiting.remove(&host).unwrap_or_default());
        self.send_queue(&host, messages).await;
        self.connected.notify_waiters();
        Ok(conn_id)
    }

    /// Sends messages that waited for `host`, in order, or drops them if it
    /// has no connection. The caller holds the `waiting` lock.
    async fn send_queue(&self, host: &Host, queue: Vec<FederationWsEnvelope>) {
        let mut dropped = 0;
        for envelope in queue {
            if self.pool.send_to_host(host, envelope).await
                == HostSend::NotConnected
            {
                dropped += 1;
            }
        }
        if dropped > 0 {
            warn!(
                "Dropped {dropped} federation messages for unreachable host {host}"
            );
        }
    }

    /// Deregisters a connection from the manager.
    pub async fn deregister_connection(&self, conn_id: ConnId) -> bool {
        self.pool.deregister_connection(conn_id).await
    }

    /// The hosts with an authenticated connection.
    pub async fn connected_hosts(&self) -> Vec<Host> {
        self.pool.hosts().await
    }

    /// Whether `host` has a connection that messages to it are sent on.
    pub async fn is_connected(&self, host: &Host) -> bool {
        self.pool.has_host(host).await
    }

    /// Whether `host`'s connection negotiated this host's preferred version
    /// of `capability`.
    pub async fn host_supports(
        &self,
        host: &Host,
        capability: Capability,
    ) -> bool {
        let Some(version) =
            preferred_version(federation_websocket, &capability)
        else {
            return false;
        };
        self.pool
            .host_supports_capability(host, &capability.with_version(version))
            .await
            .unwrap_or(false)
    }

    pub async fn authenticated_host(&self, conn_id: ConnId) -> Option<Host> {
        self.pool.authenticated_host(conn_id).await
    }

    pub async fn supports_capability(
        &self,
        conn_id: ConnId,
        capability: &VersionedCapability,
    ) -> bool {
        self.pool.supports_capability(conn_id, capability).await
    }

    /// Sends a request to the given host and waits for a reply with a timeout.
    /// Requests are sent in the order they get in line for the host, so they
    /// are admitted then, as connecting to the host may take long.
    pub async fn send_request_to_host(
        &self,
        state: &AppState,
        host: &Host,
        delegated_user: Option<UserAccount>,
        request: FederationWsRequest,
        timeout: StdDuration,
    ) -> FederationRequestResult<FederationWsReply> {
        let turn = self.lines.join(host);
        crate::admission::admit();
        // While in line, so that all of the requests waiting for a host share
        // one attempt to connect to it.
        if !self.ensure_connection(state, host).await {
            return Err(FederationRequestError::HostUnavailable {
                host: host.clone(),
            });
        }
        let turn = turn.await;
        self.send_request(host, delegated_user, request, timeout, Some(turn))
            .await
    }

    /// Sends a request to `host` only on a connection it already has, never
    /// connecting to it.
    pub async fn send_request_if_connected(
        &self,
        host: &Host,
        delegated_user: Option<UserAccount>,
        request: FederationWsRequest,
        timeout: StdDuration,
    ) -> FederationRequestResult<FederationWsReply> {
        self.send_request(host, delegated_user, request, timeout, None)
            .await
    }

    /// Sends a request to `host` on a connection it already has, ending its
    /// turn once it is sent.
    async fn send_request(
        &self,
        host: &Host,
        delegated_user: Option<UserAccount>,
        request: FederationWsRequest,
        timeout: StdDuration,
        turn: Option<Turn>,
    ) -> FederationRequestResult<FederationWsReply> {
        for capability in std::iter::once(request.capability())
            .chain(cached_by(&request).iter().cloned())
        {
            let Some(capability) = preferred_version(
                crate::capabilities::federation_websocket,
                &capability,
            )
            .map(|version| capability.with_version(version)) else {
                return Err(FederationRequestError::UnsupportedCapability {
                    host: host.clone(),
                    capability: capability.to_string(),
                });
            };
            match self.pool.host_supports_capability(host, &capability).await {
                Some(true) => {}
                Some(false) => {
                    return Err(
                        FederationRequestError::UnsupportedCapability {
                            host: host.clone(),
                            capability: capability.capability.to_string(),
                        },
                    );
                }
                // It may have closed since connecting
                None => {
                    return Err(FederationRequestError::HostUnavailable {
                        host: host.clone(),
                    });
                }
            }
        }

        let request_id = RequestId::new();
        let event_id = EventId::new();
        let envelope = FederationWsEnvelope::Request {
            request_id,
            event_id,
            delegated_user,
            request,
        };
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().await;
            // Those whose callers gave up may never have a reply
            pending.retain(|_, tx| !tx.is_closed());
            pending.insert(request_id, tx);
        }

        let sent = {
            let _waiting = self.waiting.lock().await;
            self.pool.send_to_host(host, envelope).await
        };
        if sent != HostSend::Sent {
            warn!("Failed to send federation request to {host}");
            let mut pending = self.pending.lock().await;
            pending.remove(&request_id);
            return Err(FederationRequestError::HostUnavailable {
                host: host.clone(),
            });
        }
        // It is now queued on the peer's connection in order.
        drop(turn);

        let result = tokio::time::timeout(timeout, rx).await;
        match result {
            Ok(Ok(Ok(reply))) => Ok(reply),
            Ok(Ok(Err(remote_error))) => {
                Err(FederationRequestError::Remote(Box::new(remote_error)))
            }
            Ok(Err(_)) => {
                Err(FederationRequestError::ChannelClosed { request_id })
            }
            Err(_) => {
                let mut pending = self.pending.lock().await;
                pending.remove(&request_id);
                Err(FederationRequestError::Timeout {
                    host: host.clone(),
                    request_id,
                })
            }
        }
    }

    /// Sends an update to `host` only on a connection it already has, never
    /// connecting to it or waiting for one.
    pub async fn send_update_if_connected(
        &self,
        host: &Host,
        update: FederationWsUpdate,
    ) {
        let waiting = self.waiting.lock().await;
        // Messages waiting for a connection would be sent before it.
        if waiting.contains_key(host) {
            return;
        }
        let _ = self
            .pool
            .send_to_host(
                host,
                FederationWsEnvelope::Update {
                    event_id: EventId::new(),
                    update,
                },
            )
            .await;
    }

    /// Sends `host` the update that `read` reads from the database, unless what
    /// it is about is gone, on a connection it already has. It is read once no
    /// other message can be queued before it, so that the updates for any
    /// later changes, such as a member's removal, are sent after it. `read`
    /// must not wait for a database connection meanwhile. Returns `false`
    /// without sending it if `host` has no connection.
    pub async fn send_current(
        &self,
        host: &Host,
        read: impl Future<Output = ApiResult<FederationWsUpdate>>,
    ) -> ApiResult<bool> {
        let waiting = self.waiting.lock().await;
        // The connection that they wait for lists everything again.
        if waiting.contains_key(host) {
            return Ok(false);
        }
        let update = match read.await {
            Ok(update) => update,
            Err(ApiError::NotFound) => return Ok(true),
            Err(error) => return Err(error),
        };
        let envelope = FederationWsEnvelope::Update {
            event_id: EventId::new(),
            update,
        };
        let sent = self.pool.send_to_host(host, envelope).await;
        Ok(sent != HostSend::NotConnected)
    }

    /// Sends an update to the given hosts without waiting on the network. A
    /// host without a connection, such as one that restarted, is connected to
    /// in the background and sent its waiting updates in order once it is
    /// connected, or they are dropped if it cannot be reached.
    pub async fn send_update_to_hosts(
        &self,
        hosts: &BTreeSet<Host>,
        update: FederationWsUpdate,
    ) {
        // Local-only updates never wait on the queue lock.
        if hosts.is_empty() {
            return;
        }
        let envelope = FederationWsEnvelope::Update {
            event_id: EventId::new(),
            update,
        };
        let mut waiting = self.waiting.lock().await;
        for host in hosts {
            if let Some(envelopes) = waiting.get_mut(host) {
                envelopes.push(envelope.clone());
                continue;
            }
            if self.pool.send_to_host(host, envelope.clone()).await
                == HostSend::NotConnected
                && let Some(state) = self.state.get()
            {
                waiting.insert(host.clone(), vec![envelope.clone()]);
                tokio::spawn(
                    self.clone().connect_waiting(state.clone(), host.clone()),
                );
            }
        }
    }

    /// Connects to `host` and sends it the messages waiting for it, or drops
    /// them if it can't be reached. A connection that authenticates meanwhile
    /// is given them first (see [`Self::add_connection`]).
    async fn connect_waiting(self, state: AppState, host: Host) {
        self.ensure_connection(&state, &host).await;
        let mut waiting = self.waiting.lock().await;
        if let Some(queue) = waiting.remove(&host) {
            self.send_queue(&host, queue).await;
        }
    }

    /// Sends a reply to a request from `host`.
    pub async fn send_reply(
        &self,
        host: &Host,
        request_id: RequestId,
        reply: FederationWsReply,
    ) -> bool {
        self.send_response(
            host,
            FederationWsEnvelope::Reply {
                request_id,
                event_id: EventId::new(),
                reply,
            },
        )
        .await
    }

    /// Sends an error for a request from `host`.
    pub async fn send_error(
        &self,
        host: &Host,
        request_id: Option<RequestId>,
        error: WsError,
    ) -> bool {
        self.send_response(
            host,
            FederationWsEnvelope::Error {
                request_id,
                event_id: EventId::new(),
                error,
            },
        )
        .await
    }

    /// Sends a response to a request from `host` on the connection it is sent
    /// updates on, behind any updates waiting for it, since the response may
    /// follow from them. The request's own connection may have closed since.
    async fn send_response(
        &self,
        host: &Host,
        envelope: FederationWsEnvelope,
    ) -> bool {
        let mut waiting = self.waiting.lock().await;
        if let Some(queue) = waiting.get_mut(host) {
            queue.push(envelope);
            return true;
        }
        self.pool.send_to_host(host, envelope).await == HostSend::Sent
    }

    /// Resolves a response envelope into a request ID and outcome.
    pub async fn resolve_response_envelope(
        &self,
        envelope: FederationWsEnvelope,
    ) -> bool {
        debug!(
            "Resolving federation websocket response envelope: {:#?}",
            envelope
        );
        let (request_id, outcome) = match envelope {
            FederationWsEnvelope::Reply {
                request_id, reply, ..
            } => (request_id, Ok(reply)),
            FederationWsEnvelope::Error {
                request_id: Some(request_id),
                error,
                ..
            } => (request_id, Err(error)),
            _ => return false,
        };

        let sender = {
            let mut pending = self.pending.lock().await;
            pending.remove(&request_id)
        };

        let Some(sender) = sender else {
            return false;
        };

        sender.send(outcome).is_ok()
    }

    /// Broadcasts an update to all active connections.
    pub async fn broadcast_update(&self, update: FederationWsUpdate) -> usize {
        let _waiting = self.waiting.lock().await;
        self.pool
            .broadcast(FederationWsEnvelope::Update {
                event_id: EventId::new(),
                update,
            })
            .await
    }

    /// Connects to `host` unless it is connected, returning whether it is.
    pub async fn ensure_connection(
        &self,
        state: &AppState,
        host: &Host,
    ) -> bool {
        if self.pool.has_host(host).await {
            return true;
        }
        let mut attempt = {
            let mut connecting = self.connecting.lock().await;
            match connecting.get(host) {
                Some(attempt) => attempt.clone(),
                None => {
                    // An attempt registers its connection before it leaves
                    // the map, so one may have finished since the check above.
                    if self.pool.has_host(host).await {
                        return true;
                    }
                    let manager = self.clone();
                    let state = state.clone();
                    let attempt_host = host.clone();
                    // Spawned, so that it finishes and leaves the map even if
                    // every caller waiting on it gives up.
                    let task = tokio::spawn(async move {
                        manager.connect_to_host(&state, &attempt_host).await;
                        manager.connecting.lock().await.remove(&attempt_host);
                    });
                    let connecting_map = self.connecting.clone();
                    let panicked_key = host.clone();
                    let attempt = async move {
                        // A panic skipped the removal above.
                        if task.await.is_err() {
                            connecting_map.lock().await.remove(&panicked_key);
                        }
                    }
                    .boxed()
                    .shared();
                    connecting.insert(host.clone(), attempt.clone());
                    attempt
                }
            }
        };
        // Whether it worked or not, the host may also have connected to us.
        loop {
            // Before checking, so that a connection made meanwhile is noticed
            let connected = self.connected.notified();
            if self.pool.has_host(host).await {
                return true;
            }
            tokio::select! {
                () = &mut attempt => return self.pool.has_host(host).await,
                () = connected => {}
            }
        }
    }

    fn connect_to_host<'a>(
        &'a self,
        state: &'a AppState,
        host: &'a Host,
    ) -> Pin<Box<dyn Future<Output = ()> + Send + 'a>> {
        Box::pin(async move {
            info!("Opening federation websocket to {host}");
            let claims = FederationClaims::new(
                state.config.api_url(),
                host.api_url(state.config.secure),
                Duration::minutes(5),
            );
            let token = match jsonwebtoken::encode(
                &Header::new(Algorithm::EdDSA),
                &claims,
                &state.key_manager.private_key,
            ) {
                Ok(token) => token,
                Err(error) => {
                    warn!(
                        "Failed creating federation token for {host}: {error}"
                    );
                    return;
                }
            };
            let ws_url = host.federation_ws_url(state.config.secure);
            let mut request = match ws_url.as_str().into_client_request() {
                Ok(request) => request,
                Err(error) => {
                    warn!(
                        "Failed building federation websocket request for {host}: {error}"
                    );
                    return;
                }
            };
            let auth_header = match format!("Bearer {token}").parse() {
                Ok(value) => value,
                Err(error) => {
                    warn!(
                        "Failed building federation auth header for {host}: {error}"
                    );
                    return;
                }
            };
            request.headers_mut().insert("Authorization", auth_header);

            // Connects only to an address the peer policy allows, which is
            // checked once it is resolved, so DNS can't change it after.
            let connect = async {
                let addrs = state.peer_policy.allowed_addrs(host).await?;
                let tcp_stream = TcpStream::connect(&*addrs).await?;
                tcp_stream.set_nodelay(true)?;
                let (stream, _) = client_async_tls_with_config(
                    request, tcp_stream, None, None,
                )
                .await?;
                Ok::<_, Box<dyn std::error::Error + Send + Sync>>(stream)
            };
            let stream = match tokio::time::timeout(
                StdDuration::from_secs(5),
                connect,
            )
            .await
            {
                Ok(Ok(stream)) => stream,
                Err(_) => {
                    warn!("Timed out opening federation websocket to {host}");
                    return;
                }
                Ok(Err(error)) => {
                    warn!(
                        "Failed opening federation websocket to {host}: {error}"
                    );
                    return;
                }
            };

            let offered_capabilities =
                supported_capabilities(federation_websocket);
            let hello = FederationWsEnvelope::Hello(CapabilityHello {
                negotiation_version: NEGOTIATION_VERSION,
                capabilities: offered_capabilities.clone(),
            });
            let Ok(payload) = serde_json::to_string(&hello) else {
                return;
            };
            let mut socket = FederationSocket::Outbound(Box::new(stream));
            if !matches!(
                tokio::time::timeout(
                    StdDuration::from_secs(5),
                    socket.send_text(payload),
                )
                .await,
                Ok(Ok(()))
            ) {
                warn!("Failed sending federation capability hello to {host}");
                return;
            }
            let event =
                tokio::time::timeout(HELLO_TIMEOUT, socket.recv_event()).await;
            let Ok(FederationIncomingEvent::Text(payload)) = event else {
                // Timeouts and closes are not evidence of incompatibility.
                warn!(
                    "Federation peer {host} did not send a capability welcome"
                );
                return;
            };
            let capabilities = match serde_json::from_str(&payload) {
                Ok(FederationWsEnvelope::Welcome(welcome))
                    if welcome.negotiation_version == NEGOTIATION_VERSION
                        && welcome.capabilities.iter().all(
                            |(capability, version)| {
                                offered_capabilities
                                    .get(capability)
                                    .is_some_and(|versions| {
                                        versions.contains(version)
                                    })
                            },
                        ) =>
                {
                    welcome.capabilities
                }
                _ => {
                    warn!(
                        "Federation peer {host} sent an invalid capability welcome"
                    );
                    socket
                        .close_protocol_error("Invalid capability welcome")
                        .await;
                    return;
                }
            };

            let (sender, outbound_rx) =
                mpsc::unbounded_channel::<FederationWsEnvelope>();
            let conn_id = match self
                .add_connection(host.clone(), sender, capabilities)
                .await
            {
                Ok(conn_id) => conn_id,
                Err(error) => {
                    warn!("Closing federation websocket to {host}: {error}");
                    return;
                }
            };
            let state = state.clone();
            let host = host.clone();

            let loop_task: Pin<Box<dyn Future<Output = ()> + Send>> =
                Box::pin(async move {
                    federation_socket_loop(
                        state,
                        conn_id,
                        host.clone(),
                        socket,
                        outbound_rx,
                    )
                    .await;
                    info!("Federation websocket closed for {host}");
                });
            tokio::spawn(loop_task);
        })
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, time::Duration};

    use runelink_types::{
        host::Host,
        ids::EventId,
        ws::{FederationWsEnvelope, FederationWsRequest, WsError},
    };
    use tokio::sync::mpsc;

    use super::{FederationRequestError, FederationWsManager, Lines};

    #[tokio::test]
    async fn requests_say_that_a_host_is_no_longer_connected() {
        let result = FederationWsManager::new()
            .send_request_if_connected(
                &Host::parse("example.com").unwrap(),
                None,
                FederationWsRequest::ConnectionState,
                Duration::ZERO,
            )
            .await;
        assert!(
            matches!(
                result,
                Err(FederationRequestError::HostUnavailable { .. })
            ),
            "{result:?}"
        );
    }

    fn error(code: &str) -> WsError {
        WsError {
            code: code.into(),
            message: String::new(),
            details: None,
        }
    }

    #[tokio::test]
    async fn new_connections_send_waiting_messages_first() {
        let manager = FederationWsManager::new();
        let host = Host::parse("example.com").unwrap();
        let (sender, mut receiver) = mpsc::unbounded_channel();
        manager.waiting.lock().await.insert(
            host.clone(),
            vec![FederationWsEnvelope::Error {
                request_id: None,
                event_id: EventId::new(),
                error: error("waiting"),
            }],
        );
        // A response waits behind the waiting messages.
        manager.send_error(&host, None, error("queued")).await;
        manager
            .add_connection(host.clone(), sender, BTreeMap::new())
            .await
            .unwrap();
        manager.send_error(&host, None, error("direct")).await;
        for code in ["waiting", "queued", "direct"] {
            let Ok(FederationWsEnvelope::Error { error, .. }) =
                receiver.try_recv()
            else {
                panic!("expected an error envelope");
            };
            assert_eq!(error.code, code);
        }
        assert!(manager.waiting.lock().await.is_empty());
    }

    #[tokio::test]
    async fn requests_take_turns_in_the_order_they_got_in_line() {
        let lines = Lines::default();
        let host = Host::parse("example.com").unwrap();
        let first = lines.join(&host);
        let second = lines.join(&host);
        let third = lines.join(&host);
        let (sender, mut receiver) = mpsc::unbounded_channel();
        for (name, turn) in [("third", third), ("second", second)] {
            let sender = sender.clone();
            tokio::spawn(async move {
                let _turn = turn.await;
                sender.send(name).unwrap();
            });
        }
        let turn = first.await;
        tokio::task::yield_now().await;
        assert!(receiver.try_recv().is_err());
        // Other hosts have lines of their own.
        lines.join(&Host::parse("example.org").unwrap()).await;
        drop(turn);
        assert_eq!(receiver.recv().await, Some("second"));
        assert_eq!(receiver.recv().await, Some("third"));
    }
}
