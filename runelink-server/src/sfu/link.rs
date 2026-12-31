//! A host's connection to its SFU, and running that as a child process.

use std::{
    collections::HashMap,
    fmt,
    net::SocketAddr,
    path::PathBuf,
    process::Stdio,
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, Instant},
};

use axum::{
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::HeaderMap,
    response::Response,
};
use futures_util::{SinkExt, StreamExt};
use runelink_types::call::{
    CallNegotiation, CallParticipantId, CallSecret, SfuId,
};
use sha2::{Digest, Sha256};
use tokio::{
    io::AsyncWriteExt,
    process::Command,
    sync::{mpsc, oneshot},
    time,
};

use super::protocol::{HostToSfu, MediaEvent, SfuConfig, SfuToHost};
use crate::{
    admission,
    auth_service::generate_token,
    bearer_auth::extract_bearer_token,
    config::CallAddrs,
    error::{ApiError, ApiResult},
    state::AppState,
};

const NEGOTIATE_TIMEOUT: Duration = Duration::from_secs(5);
/// The longest offer, together with what comes with it. A media section takes
/// about 2 KB, and a client needs one for each stream in the call.
const MAX_NEGOTIATION_BYTES: usize = 128 * 1024;
/// An SFU that sent nothing for this long is stuck, or never came up. It pings
/// every second.
const STUCK_TIMEOUT: Duration = Duration::from_secs(15);
/// How long to wait before starting an SFU that stopped again, doubling up to
/// the maximum, unless it ran for longer than that.
const RESTART_INITIAL_DELAY: Duration = Duration::from_millis(100);
const RESTART_MAX_DELAY: Duration = Duration::from_secs(30);
/// What an SFU logs. The crates that read what clients send would let them fill
/// the log.
const LOG: &str = "info,str0m=off,dimpl=off,is=off,sctp_proto=off";

/// What happened to the SFU or its media connections, in order
#[derive(Debug)]
pub enum SfuEvent {
    /// The SFU stopped, and every media connection with it. The next one, if
    /// it is ready, knows of no participants.
    Replaced(Option<SfuId>),
    Media(MediaEvent),
}

pub type SfuEvents = mpsc::UnboundedReceiver<SfuEvent>;

/// Sends requests to the SFU, while one is connected.
#[derive(Clone)]
pub struct SfuLink(Arc<Mutex<Inner>>);

struct Inner {
    /// What an SFU has to authenticate with. None is accepted without it.
    secret: Option<String>,
    connected: Option<ConnectedSfu>,
    /// When the SFU was started, or last sent something
    last_active: Instant,
    events: mpsc::UnboundedSender<SfuEvent>,
}

struct ConnectedSfu {
    id: SfuId,
    messages: mpsc::UnboundedSender<HostToSfu>,
    /// Negotiations waiting for their answers
    requests: HashMap<u64, oneshot::Sender<Result<CallSecret, String>>>,
    next_request: u64,
}

impl fmt::Debug for SfuLink {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SfuLink").finish_non_exhaustive()
    }
}

fn unavailable() -> ApiError {
    ApiError::Internal("Calls are unavailable right now".into())
}

impl SfuLink {
    pub fn new() -> (Self, SfuEvents) {
        let (events, receiver) = mpsc::unbounded_channel();
        let inner = Inner {
            secret: None,
            connected: None,
            last_active: Instant::now(),
            events,
        };
        (Self(Arc::new(Mutex::new(inner))), receiver)
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.0
            .lock()
            .expect("nothing panics while holding the lock")
    }

    /// Gets the answer to a client's offer.
    pub async fn negotiate(
        &self,
        negotiation: CallNegotiation,
    ) -> ApiResult<CallSecret> {
        // The SFU would stop if a message was too large for a WebSocket
        let json = serde_json::to_string(&negotiation).expect("it is JSON");
        if json.len() > MAX_NEGOTIATION_BYTES {
            return Err(ApiError::BadRequest("The offer is too long".into()));
        }
        let (reply, answer) = oneshot::channel();
        {
            let mut inner = self.lock();
            let sfu = inner.connected.as_mut().ok_or_else(unavailable)?;
            let request = sfu.next_request;
            sfu.next_request += 1;
            sfu.requests.insert(request, reply);
            let message = HostToSfu::Negotiate {
                request,
                negotiation,
            };
            sfu.messages.send(message).map_err(|_| unavailable())?;
        }
        admission::admit();
        match time::timeout(NEGOTIATE_TIMEOUT, answer).await {
            Ok(Ok(result)) => result.map_err(ApiError::BadRequest),
            // The SFU stopped, or is stuck and will be
            _ => Err(unavailable()),
        }
    }

    /// Ends a participant's media connection, if they have one.
    pub fn remove(&self, participant_id: CallParticipantId) {
        if let Some(sfu) = &self.lock().connected {
            // Fails only once the SFU stopped, and its connections with it
            let _ = sfu.messages.send(HostToSfu::Remove { participant_id });
        }
    }

    fn connected(&self, id: SfuId, messages: mpsc::UnboundedSender<HostToSfu>) {
        let mut inner = self.lock();
        let sfu = ConnectedSfu {
            id,
            messages,
            requests: HashMap::new(),
            next_request: 0,
        };
        inner.connected = Some(sfu);
        let _ = inner.events.send(SfuEvent::Replaced(Some(id)));
    }

    fn disconnected(&self, id: SfuId) {
        let mut inner = self.lock();
        if inner.connected.as_ref().is_some_and(|sfu| sfu.id == id) {
            inner.connected = None;
            let _ = inner.events.send(SfuEvent::Replaced(None));
        }
    }

    /// Handles a message from the SFU `id`, unless another replaced it.
    fn received(&self, id: SfuId, message: SfuToHost) {
        let mut inner = self.lock();
        let Some(sfu) = inner.connected.as_mut().filter(|sfu| sfu.id == id)
        else {
            return;
        };
        match message {
            SfuToHost::Hello { .. } => {}
            SfuToHost::Negotiated { request, result } => {
                if let Some(reply) = sfu.requests.remove(&request) {
                    let _ = reply.send(result);
                }
            }
            SfuToHost::Media(event) => {
                let _ = inner.events.send(SfuEvent::Media(event));
            }
        }
    }
}

/// GET /internal/sfu, which SFUs connect to
pub async fn connect(
    State(state): State<AppState>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> ApiResult<Response> {
    let secret = state.sfu.lock().secret.clone().ok_or(ApiError::NotFound)?;
    let given = extract_bearer_token(&headers)?;
    // Comparing hashes takes the same time however much of it is right
    if Sha256::digest(&given) != Sha256::digest(&secret) {
        return Err(ApiError::AuthError("Invalid SFU secret".into()));
    }
    Ok(upgrade.on_upgrade(move |socket| serve(state, socket)))
}

async fn serve(state: AppState, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let mut messages = async || {
        while let Some(Ok(message)) = stream.next().await {
            state.sfu.lock().last_active = Instant::now();
            if let Message::Text(text) = message {
                return serde_json::from_str::<SfuToHost>(&text)
                    .inspect_err(|e| log::warn!("Invalid SFU message: {e}"))
                    .ok();
            }
        }
        None
    };
    let Some(SfuToHost::Hello { sfu_id }) = messages().await else {
        return;
    };
    let (sender, mut outgoing) = mpsc::unbounded_channel();
    let _ = sender.send(HostToSfu::Welcome {
        public_key: state.key_manager.public_jwk.x.clone(),
    });
    state.sfu.connected(sfu_id, sender);
    log::info!("SFU {sfu_id} connected");
    let send = async {
        while let Some(message) = outgoing.recv().await {
            let json =
                serde_json::to_string(&message).expect("messages are JSON");
            if sink.send(Message::text(json)).await.is_err() {
                break;
            }
        }
    };
    let receive = async {
        while let Some(message) = messages().await {
            state.sfu.received(sfu_id, message);
        }
    };
    tokio::select! {
        () = send => {}
        () = receive => {}
    }
    log::warn!("SFU {sfu_id} disconnected");
    state.sfu.disconnected(sfu_id);
}

/// Runs an SFU as a child process, and starts another when it stops.
/// `host_addr` is where it can reach this host.
pub async fn run_local(
    state: AppState,
    call_addrs: CallAddrs,
    host_addr: SocketAddr,
) {
    let mut delay = RESTART_INITIAL_DELAY;
    loop {
        let started_at = Instant::now();
        match run_once(&state, call_addrs, host_addr).await {
            Ok(status) => log::error!("The SFU stopped: {status}"),
            Err(error) => log::error!("Failed running the SFU: {error}"),
        }
        state.sfu.lock().secret = None;
        if started_at.elapsed() > RESTART_MAX_DELAY {
            delay = RESTART_INITIAL_DELAY;
        }
        time::sleep(delay).await;
        delay = (delay * 2).min(RESTART_MAX_DELAY);
    }
}

async fn run_once(
    state: &AppState,
    call_addrs: CallAddrs,
    host_addr: SocketAddr,
) -> std::io::Result<std::process::ExitStatus> {
    let secret = generate_token();
    {
        let mut inner = state.sfu.lock();
        inner.secret = Some(secret.clone());
        inner.last_active = Instant::now();
    }
    // On Linux, this still is this version after an update replaced the file
    let program = if cfg!(target_os = "linux") {
        PathBuf::from("/proc/self/exe")
    } else {
        std::env::current_exe()?
    };
    let mut child = Command::new(program)
        .arg("sfu")
        // It parses what the internet sends, so it gets none of the host's
        // secrets
        .env_clear()
        // Which Windows needs to open sockets
        .envs(std::env::var_os("SystemRoot").map(|root| ("SystemRoot", root)))
        .env(
            "RUST_LOG",
            std::env::var_os("RUST_LOG").unwrap_or(LOG.into()),
        )
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let mut stdin = child.stdin.take().expect("stdin is piped");
    let config = SfuConfig {
        url: format!("ws://{host_addr}/internal/sfu"),
        secret,
        bind_addr: call_addrs.bind,
        public_addr: call_addrs.public,
    };
    let line = serde_json::to_string(&config)? + "\n";
    // Fails if the SFU already stopped, whose status says more
    let _ = stdin.write_all(line.as_bytes()).await;
    // It stops when stdin closes, so it never outlives this process
    let status = loop {
        if let Ok(status) = time::timeout(STUCK_TIMEOUT, child.wait()).await {
            break status;
        }
        if state.sfu.lock().last_active.elapsed() > STUCK_TIMEOUT {
            log::error!("The SFU is stuck");
            child.start_kill()?;
        }
    };
    drop(stdin);
    status
}
