use std::{fmt, pin::Pin, sync::Arc, time::Duration};

use axum::{
    extract::{
        State,
        ws::{
            CloseFrame as AxumCloseFrame, Message as AxumMessage, WebSocket,
            WebSocketUpgrade, close_code,
        },
    },
    http::HeaderMap,
    response::IntoResponse,
};
use futures_util::{FutureExt, SinkExt, StreamExt};
use runelink_types::{
    capability::{
        CapabilityWelcome, NegotiatedCapabilities, negotiate_capabilities,
        supported_capabilities, versions::NEGOTIATION_VERSION,
    },
    host::Host,
    ids::RequestId,
    ws::{ClientWsEnvelope, FederationWsEnvelope, WsError},
};
use serde::Deserialize;
use tokio::{
    net::TcpStream,
    sync::{Semaphore, mpsc},
    time::{Instant, Interval, MissedTickBehavior},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::protocol::{
        CloseFrame as WsCloseFrame, Message as WsMessage,
        frame::coding::CloseCode,
    },
};

use super::handlers::{
    MAX_IN_FLIGHT_CLIENT_REQUESTS, handle_client_message,
    handle_federation_messages,
};
use crate::{
    auth::Principal,
    auth_service,
    bearer_auth::FederationAuth,
    capabilities::{
        client_websocket, federation_websocket, log_version_mismatches,
    },
    error::ApiError,
    ids::ConnId,
    state::AppState,
};

pub(super) const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
// How long to wait for the peer's close reply, so the close frame is not lost
// to a connection reset.
const CLOSE_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(1);
// How often a socket is pinged, so that an idle peer still sends pongs.
const PING_INTERVAL: Duration = Duration::from_secs(5);
// How long a socket may receive nothing, not even a pong, before it is closed,
// so that a peer that went away without closing it is noticed. It is longer
// than the ping interval, which leaves the peer time to answer a ping.
//
// A socket is not read while a received message is handled, so the timeout
// is not checked then, and starts over once handling ends. Hosts keep pinging
// while they handle a message, so their peers keep receiving something.
const RECEIVE_TIMEOUT: Duration = Duration::from_secs(10);
// How long a send may take before the socket is closed, so that a peer that
// stopped reading cannot hold up the loop.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

/// When to ping a socket, starting one interval from now.
fn ping_interval() -> Interval {
    let mut pings =
        tokio::time::interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
    pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
    pings
}

/// Sends on a socket within [`SEND_TIMEOUT`].
async fn send_within<E: fmt::Display>(
    send: impl Future<Output = Result<(), E>>,
) -> Result<(), String> {
    match tokio::time::timeout(SEND_TIMEOUT, send).await {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(_) => Err("timed out".into()),
    }
}

pub enum FederationSocket {
    Inbound(Box<WebSocket>),
    Outbound(Box<WebSocketStream<MaybeTlsStream<TcpStream>>>),
}

pub(super) enum FederationIncomingEvent {
    Text(String),
    Closed,
    Ignored,
    Error(String),
}

impl FederationSocket {
    pub(super) async fn send_text(
        &mut self,
        payload: String,
    ) -> Result<(), String> {
        match self {
            FederationSocket::Inbound(socket) => socket
                .send(AxumMessage::Text(payload.into()))
                .await
                .map_err(|error| error.to_string()),
            FederationSocket::Outbound(socket) => socket
                .send(WsMessage::Text(payload.into()))
                .await
                .map_err(|error| error.to_string()),
        }
    }

    async fn send_ping(&mut self) -> Result<(), String> {
        match self {
            FederationSocket::Inbound(socket) => socket
                .send(AxumMessage::Ping(Default::default()))
                .await
                .map_err(|error| error.to_string()),
            FederationSocket::Outbound(socket) => socket
                .send(WsMessage::Ping(Default::default()))
                .await
                .map_err(|error| error.to_string()),
        }
    }

    /// Closes the socket after a failed capability negotiation.
    pub(super) async fn close_protocol_error(&mut self, reason: &str) {
        match self {
            FederationSocket::Inbound(socket) => {
                close_axum_protocol_error(socket, reason).await;
            }
            FederationSocket::Outbound(socket) => {
                let _ = socket
                    .send(WsMessage::Close(Some(WsCloseFrame {
                        code: CloseCode::Protocol,
                        reason: reason.into(),
                    })))
                    .await;
                let _ = tokio::time::timeout(CLOSE_HANDSHAKE_TIMEOUT, async {
                    while matches!(
                        socket.next().await,
                        Some(Ok(message)) if !message.is_close()
                    ) {}
                })
                .await;
            }
        }
    }

    pub(super) async fn recv_event(&mut self) -> FederationIncomingEvent {
        match self {
            FederationSocket::Inbound(socket) => match socket.recv().await {
                Some(Ok(AxumMessage::Text(payload))) => {
                    FederationIncomingEvent::Text(payload.to_string())
                }
                Some(Ok(AxumMessage::Close(_))) | None => {
                    FederationIncomingEvent::Closed
                }
                Some(Ok(AxumMessage::Binary(_)))
                | Some(Ok(AxumMessage::Ping(_)))
                | Some(Ok(AxumMessage::Pong(_))) => {
                    FederationIncomingEvent::Ignored
                }
                Some(Err(error)) => {
                    FederationIncomingEvent::Error(error.to_string())
                }
            },
            FederationSocket::Outbound(socket) => match socket.next().await {
                Some(Ok(WsMessage::Text(payload))) => {
                    FederationIncomingEvent::Text(payload.to_string())
                }
                Some(Ok(WsMessage::Close(_))) | None => {
                    FederationIncomingEvent::Closed
                }
                Some(Ok(WsMessage::Binary(_)))
                | Some(Ok(WsMessage::Ping(_)))
                | Some(Ok(WsMessage::Pong(_)))
                | Some(Ok(WsMessage::Frame(_))) => {
                    FederationIncomingEvent::Ignored
                }
                Some(Err(error)) => {
                    FederationIncomingEvent::Error(error.to_string())
                }
            },
        }
    }
}

/// The most messages from a peer that are read before they are handled.
const MAX_READ_AHEAD: usize = 64;

/// A received message being handled. A socket loop reads the next message
/// only once it is done, which keeps a connection's requests in order (see
/// [`crate::admission`]), but keeps sending meanwhile.
type Handling<'a> = Pin<Box<dyn Future<Output = ()> + Send + 'a>>;

async fn finish(handling: &mut Option<Handling<'_>>) {
    if let Some(handling) = handling {
        handling.await;
    }
}

pub async fn client_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| client_ws_loop(state, headers, socket))
}

pub async fn federation_ws(
    ws: WebSocketUpgrade,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> impl IntoResponse {
    ws.on_upgrade(move |socket| {
        federation_ws_upgrade_loop(state, headers, socket)
    })
}

async fn client_ws_loop(
    state: AppState,
    headers: HeaderMap,
    mut socket: WebSocket,
) {
    let Some(capabilities) = negotiate_client_socket(&mut socket).await else {
        return;
    };
    let (sender, mut outbound_rx) =
        mpsc::unbounded_channel::<ClientWsEnvelope>();
    let conn_id = state
        .client_ws_manager
        .register_connection(sender, capabilities)
        .await;

    if let Ok(Principal::Client(auth)) =
        Principal::from_client_headers(&headers, &state).await
    {
        let _ =
            auth_service::authenticate_connection(&state, conn_id, auth).await;
    }

    let in_flight = Arc::new(Semaphore::new(MAX_IN_FLIGHT_CLIENT_REQUESTS));
    let mut handling: Option<Handling<'_>> = None;
    let mut pings = ping_interval();
    let mut receive_deadline = Instant::now() + RECEIVE_TIMEOUT;
    loop {
        tokio::select! {
            () = finish(&mut handling), if handling.is_some() => {
                handling = None;
                receive_deadline = Instant::now() + RECEIVE_TIMEOUT;
            }
            outbound = outbound_rx.recv() => {
                let Some(envelope) = outbound else {
                    break;
                };
                match serde_json::to_string(&envelope) {
                    Ok(payload) => {
                        if let Err(error) = send_within(socket.send(AxumMessage::Text(payload.into()))).await {
                            log::warn!("Client websocket send error: {error}");
                            break;
                        }
                    }
                    Err(error) => {
                        log::warn!("Failed to serialize client websocket message: {error}");
                    }
                }
            }
            _ = pings.tick() => {
                if let Err(error) = send_within(socket.send(AxumMessage::Ping(Default::default()))).await {
                    log::warn!("Client websocket ping error: {error}");
                    break;
                }
            }
            // A message that is already waiting is read before the timeout.
            incoming = tokio::time::timeout_at(receive_deadline, socket.recv()), if handling.is_none() => {
                let Ok(incoming) = incoming else {
                    log::info!("Closing a client websocket that sent nothing for {RECEIVE_TIMEOUT:?}");
                    break;
                };
                receive_deadline = Instant::now() + RECEIVE_TIMEOUT;
                match incoming {
                    Some(Ok(AxumMessage::Text(payload))) => {
                        match serde_json::from_str::<ClientWsEnvelope>(&payload) {
                            Ok(message) => {
                                handling = Some(Box::pin(handle_client_message(&state, conn_id, message, &in_flight)));
                            }
                            Err(error) => {
                                log::warn!("Failed to parse client websocket message: {error}");
                                if let Some((request_id, error)) = parse_error_reply(&payload, &error) {
                                    let _ = state.client_ws_manager.send_error_to_connection(conn_id, Some(request_id), error).await;
                                }
                            }
                        }
                    }
                    Some(Ok(AxumMessage::Close(_))) | None => break,
                    Some(Ok(AxumMessage::Binary(_))) | Some(Ok(AxumMessage::Ping(_))) | Some(Ok(AxumMessage::Pong(_))) => {}
                    Some(Err(error)) => {
                        log::warn!("Client websocket receive error: {error}");
                        break;
                    }
                }
            }
        }
    }
    // Closed before waiting on the message being handled.
    drop(socket);
    if let Some(handling) = handling {
        handling.await;
    }

    let _ = state.client_ws_manager.deregister_connection(conn_id).await;
}

/// The error to reply with to a message that failed to parse, if it is a
/// request whose ID can be read. Other messages are only logged, so hosts never
/// trade errors about each other's replies.
fn parse_error_reply(
    payload: &str,
    error: &serde_json::Error,
) -> Option<(RequestId, WsError)> {
    let value = serde_json::from_str::<serde_json::Value>(payload).ok()?;
    if value["type"] != "request" {
        return None;
    }
    let request_id =
        RequestId::deserialize(value.pointer("/data/request_id")?).ok()?;
    let error =
        ApiError::BadRequest(format!("Could not parse request: {error}"));
    Some((request_id, error.into()))
}

async fn federation_ws_upgrade_loop(
    state: AppState,
    headers: HeaderMap,
    socket: WebSocket,
) {
    let auth = match FederationAuth::from_headers(&headers, &state).await {
        Ok(auth) => auth,
        Err(error) => {
            log::warn!(
                "Rejected unauthenticated federation websocket: {error}"
            );
            return;
        }
    };
    let host = auth.host().clone();
    let mut socket = FederationSocket::Inbound(Box::new(socket));
    let Some(capabilities) =
        negotiate_federation_socket(&host, &mut socket).await
    else {
        return;
    };
    let (sender, outbound_rx) =
        mpsc::unbounded_channel::<FederationWsEnvelope>();
    let conn_id = match state
        .federation_ws_manager
        .add_connection(host.clone(), sender, capabilities)
        .await
    {
        Ok(conn_id) => conn_id,
        Err(error) => {
            log::warn!("Closing federation websocket from {host}: {error}");
            return;
        }
    };

    federation_socket_loop(state, conn_id, host, socket, outbound_rx).await;
}

async fn negotiate_client_socket(
    socket: &mut WebSocket,
) -> Option<NegotiatedCapabilities> {
    let message = tokio::time::timeout(HELLO_TIMEOUT, socket.recv()).await;
    let payload = match message {
        Ok(Some(Ok(AxumMessage::Text(payload)))) => payload,
        // The client went away during the handshake.
        Ok(None | Some(Ok(AxumMessage::Close(_))) | Some(Err(_))) => {
            return None;
        }
        // Timeouts and non-text frames are not evidence of incompatibility, so
        // the client is not told it is incompatible.
        _ => {
            log::warn!("Client websocket did not send a capability hello");
            return None;
        }
    };
    let hello = match serde_json::from_str(&payload) {
        Ok(ClientWsEnvelope::Hello(hello))
            if hello.negotiation_version == NEGOTIATION_VERSION =>
        {
            hello
        }
        _ => {
            let reason = hello_rejection(&payload);
            log::warn!("Rejected client websocket: {reason}");
            close_axum_protocol_error(socket, &reason).await;
            return None;
        }
    };
    let capabilities = negotiate_capabilities(
        &hello.capabilities,
        &supported_capabilities(client_websocket),
    );
    log_version_mismatches(
        "Client websocket",
        &hello.capabilities,
        &capabilities,
        client_websocket,
    );
    let welcome = ClientWsEnvelope::Welcome(CapabilityWelcome {
        rejected_capabilities: Some(
            runelink_types::capability::rejected_capabilities(
                &hello.capabilities,
                &capabilities,
                client_websocket,
            ),
        ),
        negotiation_version: NEGOTIATION_VERSION,
        capabilities: capabilities.clone(),
        server_version: env!("CARGO_PKG_VERSION").to_string(),
    });
    let payload = serde_json::to_string(&welcome).ok()?;
    send_within(socket.send(AxumMessage::Text(payload.into())))
        .await
        .ok()?;
    Some(capabilities)
}

/// Explains why a first message is not an acceptable hello. The negotiation
/// version is read on its own, so hellos from newer negotiation versions get an
/// accurate reason even if the rest of their shape changed.
fn hello_rejection(payload: &str) -> String {
    let version = serde_json::from_str::<serde_json::Value>(payload)
        .ok()
        .and_then(|value| value.pointer("/data/negotiation_version")?.as_u64());
    match version {
        Some(version) if version != u64::from(NEGOTIATION_VERSION) => {
            format!("Unsupported negotiation version {version}")
        }
        _ => "Invalid capability hello".into(),
    }
}

/// Closes a socket whose capability negotiation failed, so the peer can tell an
/// incompatible host apart from a dropped connection.
async fn close_axum_protocol_error(socket: &mut WebSocket, reason: &str) {
    let _ = socket
        .send(AxumMessage::Close(Some(AxumCloseFrame {
            code: close_code::PROTOCOL,
            reason: reason.into(),
        })))
        .await;
    let _ = tokio::time::timeout(CLOSE_HANDSHAKE_TIMEOUT, async {
        while matches!(
            socket.recv().await,
            Some(Ok(message)) if !matches!(message, AxumMessage::Close(_))
        ) {}
    })
    .await;
}

async fn negotiate_federation_socket(
    host: &Host,
    socket: &mut FederationSocket,
) -> Option<NegotiatedCapabilities> {
    let event = tokio::time::timeout(HELLO_TIMEOUT, socket.recv_event()).await;
    let payload = match event {
        Ok(FederationIncomingEvent::Text(payload)) => payload,
        // The peer went away during the handshake.
        Ok(
            FederationIncomingEvent::Closed | FederationIncomingEvent::Error(_),
        ) => {
            return None;
        }
        // Timeouts and non-text frames are not evidence of incompatibility, so
        // the peer is not told it is incompatible.
        _ => {
            log::warn!(
                "Federation websocket from {host} did not send a capability hello"
            );
            return None;
        }
    };
    let hello = match serde_json::from_str(&payload) {
        Ok(FederationWsEnvelope::Hello(hello))
            if hello.negotiation_version == NEGOTIATION_VERSION =>
        {
            hello
        }
        _ => {
            let reason = hello_rejection(&payload);
            log::warn!("Rejected federation websocket from {host}: {reason}");
            socket.close_protocol_error(&reason).await;
            return None;
        }
    };
    let capabilities = negotiate_capabilities(
        &hello.capabilities,
        &supported_capabilities(federation_websocket),
    );
    log_version_mismatches(
        &format!("Federation peer {host}"),
        &hello.capabilities,
        &capabilities,
        federation_websocket,
    );
    let welcome = FederationWsEnvelope::Welcome(CapabilityWelcome {
        rejected_capabilities: Some(
            runelink_types::capability::rejected_capabilities(
                &hello.capabilities,
                &capabilities,
                federation_websocket,
            ),
        ),
        negotiation_version: NEGOTIATION_VERSION,
        capabilities: capabilities.clone(),
        server_version: env!("CARGO_PKG_VERSION").to_string(),
    });
    send_within(socket.send_text(serde_json::to_string(&welcome).ok()?))
        .await
        .ok()?;
    Some(capabilities)
}

pub async fn federation_socket_loop(
    state: AppState,
    conn_id: ConnId,
    host: Host,
    mut socket: FederationSocket,
    mut outbound_rx: mpsc::UnboundedReceiver<FederationWsEnvelope>,
) {
    state.presence.peer_connected(host.clone());
    let mut handling: Option<Handling<'_>> = None;
    let mut pings = ping_interval();
    let mut receive_deadline = Instant::now() + RECEIVE_TIMEOUT;
    loop {
        tokio::select! {
            () = finish(&mut handling), if handling.is_some() => {
                handling = None;
                receive_deadline = Instant::now() + RECEIVE_TIMEOUT;
            }
            outbound = outbound_rx.recv() => {
                let Some(envelope) = outbound else {
                    break;
                };
                match serde_json::to_string(&envelope) {
                    Ok(payload) => {
                        if let Err(error) = send_within(socket.send_text(payload)).await {
                            log::warn!("Federation websocket send error: {error}");
                            break;
                        }
                    }
                    Err(error) => {
                        log::warn!("Failed to serialize federation websocket message: {error}");
                    }
                }
            }
            _ = pings.tick() => {
                if let Err(error) = send_within(socket.send_ping()).await {
                    log::warn!("Federation websocket ping error: {error}");
                    break;
                }
            }
            // A message that is already waiting is read before the timeout.
            incoming = tokio::time::timeout_at(receive_deadline, socket.recv_event()), if handling.is_none() => {
                let Ok(incoming) = incoming else {
                    log::info!("Closing the federation websocket with {host}, which sent nothing for {RECEIVE_TIMEOUT:?}");
                    break;
                };
                receive_deadline = Instant::now() + RECEIVE_TIMEOUT;
                // Along with what has arrived already, without waiting for more
                let mut messages = Vec::new();
                let mut closed = false;
                let mut next = Some(incoming);
                while let Some(incoming) = next {
                    match incoming {
                        FederationIncomingEvent::Text(payload) => {
                            match serde_json::from_str::<FederationWsEnvelope>(&payload) {
                                Ok(message) => messages.push(message),
                                Err(error) => {
                                    log::warn!("Failed to parse federation websocket message: {error}");
                                    if let Some((request_id, error)) = parse_error_reply(&payload, &error) {
                                        let _ = state.federation_ws_manager.send_error(&host, Some(request_id), error).await;
                                    }
                                }
                            }
                        }
                        FederationIncomingEvent::Closed => closed = true,
                        FederationIncomingEvent::Ignored => {}
                        FederationIncomingEvent::Error(error) => {
                            log::warn!("Federation websocket receive error: {error}");
                            closed = true;
                        }
                    }
                    next = if closed || messages.len() == MAX_READ_AHEAD {
                        None
                    } else {
                        socket.recv_event().now_or_never()
                    };
                }
                if !messages.is_empty() {
                    handling = Some(Box::pin(handle_federation_messages(&state, conn_id, messages)));
                }
                if closed {
                    break;
                }
            }
        }
    }
    // Closed before waiting on the message being handled.
    drop(socket);
    if let Some(handling) = handling {
        handling.await;
    }

    let _ = state
        .federation_ws_manager
        .deregister_connection(conn_id)
        .await;
    state.presence.peer_disconnected(host);
}

#[cfg(test)]
mod tests {
    use super::{Host, hello_rejection, parse_error_reply};

    #[tokio::test]
    async fn client_and_federation_welcomes_resolve_every_offer() {
        use futures_util::{SinkExt, StreamExt};
        for federation in [false, true] {
            let app = axum::Router::new().route(
                "/ws",
                axum::routing::get(
                    move |upgrade: axum::extract::WebSocketUpgrade| async move {
                        upgrade.on_upgrade(move |mut socket| async move {
                            if federation {
                                super::negotiate_federation_socket(
                                    &Host::parse("test").unwrap(),
                                    &mut super::FederationSocket::Inbound(
                                        Box::new(socket),
                                    ),
                                )
                                .await;
                            } else {
                                super::negotiate_client_socket(&mut socket)
                                    .await;
                            }
                        })
                    },
                ),
            );
            let listener =
                tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let task = tokio::spawn(async move {
                axum::serve(listener, app).await.unwrap();
            });
            let (mut socket, _) =
                tokio_tungstenite::connect_async(format!("ws://{address}/ws"))
                    .await
                    .unwrap();
            socket.send(tokio_tungstenite::tungstenite::Message::Text(r#"{"type":"hello","data":{"negotiation_version":1,"capabilities":{"messages.read":["2020.01.01"],"channels.read":["2026.12.26"],"vendor.unknown":["2020.01.01"]}}}"#.into())).await.unwrap();
            let payload =
                socket.next().await.unwrap().unwrap().into_text().unwrap();
            let welcome: serde_json::Value =
                serde_json::from_str(&payload).unwrap();
            assert_eq!(welcome["type"], "welcome");
            assert_eq!(
                welcome["data"]["capabilities"]["channels.read"],
                "2026.12.26"
            );
            assert_eq!(
                welcome["data"]["rejected_capabilities"]["messages.read"],
                serde_json::json!(["2026.12.31"])
            );
            assert_eq!(
                welcome["data"]["rejected_capabilities"]["vendor.unknown"],
                serde_json::json!([])
            );
            task.abort();
        }
    }

    #[test]
    fn hello_rejection_reports_newer_negotiation_versions() {
        assert_eq!(
            hello_rejection(
                r#"{"type":"hello","data":{"negotiation_version":2,"offers":[]}}"#
            ),
            "Unsupported negotiation version 2"
        );
        assert_eq!(
            hello_rejection(
                r#"{"type":"hello","data":{"negotiation_version":1}}"#
            ),
            "Invalid capability hello"
        );
        assert_eq!(hello_rejection("not json"), "Invalid capability hello");
    }

    #[test]
    fn parse_error_reply_answers_only_requests_with_ids() {
        let id = "00000000-0000-0000-0000-000000000001";
        let reply = |payload: &str| {
            let error =
                serde_json::from_str::<serde_json::Value>("x").unwrap_err();
            parse_error_reply(payload, &error)
                .map(|(request_id, error)| (request_id.to_string(), error.code))
        };
        assert_eq!(
            reply(&format!(
                r#"{{"type":"request","data":{{"request_id":"{id}"}}}}"#
            )),
            Some((id.into(), "bad_request".into()))
        );
        for payload in [
            format!(r#"{{"type":"reply","data":{{"request_id":"{id}"}}}}"#),
            format!(r#"{{"type":"error","data":{{"request_id":"{id}"}}}}"#),
            r#"{"type":"request","data":{"request_id":"nope"}}"#.into(),
            r#"{"type":"request","data":{}}"#.into(),
            "not json".into(),
        ] {
            assert_eq!(reply(&payload), None, "{payload}");
        }
    }
}
