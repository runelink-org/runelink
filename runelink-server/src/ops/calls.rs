//! Prototype of the owning host's side of calls: who may join, who is in
//! each call, and the internal API to the SFU process.
//!
//! Participants are listed from what the SFU reports, never from requests, so
//! the SFU's media connections decide who is in a call.

use std::{
    collections::{HashMap, HashSet},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    extract::{
        State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{SinkExt, StreamExt};
use jsonwebtoken::{Algorithm, Header};
use runelink_types::{
    call::{
        Call, CallId, CallJoinClaims, CallParticipant, CallParticipantId,
        CallReply, CallRequest, CallStream, ChannelCall, HostToSfu, SfuToHost,
    },
    channel::{TextChannelId, TextChannelOwner, TextChannelRef},
    user::UserRef,
    ws::{
        ClientWsUpdate, FederationWsReply, FederationWsRequest,
        FederationWsUpdate,
    },
};
use time::OffsetDateTime;
use tokio::{
    io::AsyncWriteExt,
    sync::{mpsc, oneshot},
};
use uuid::Uuid;

use super::federation;
use crate::{
    auth::Session,
    config::Locality,
    error::{ApiError, ApiResult},
    queries,
    state::AppState,
};

/// How long a join token works, and how long a place without a media
/// connection is kept.
const JOIN_TIMEOUT: Duration = Duration::from_secs(30);
const SFU_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Debug, Default)]
pub struct Calls(Arc<Mutex<Inner>>);

#[derive(Debug, Default)]
struct Inner {
    /// What the local SFU process authenticates to this host with
    secret: String,
    sfu: Option<(Uuid, mpsc::UnboundedSender<HostToSfu>)>,
    calls: HashMap<TextChannelId, LocalCall>,
    /// Of the newest state sent, in microseconds since 1970
    revision: u64,
    requests: HashMap<u64, oneshot::Sender<Result<String, String>>>,
    next_request: u64,
}

#[derive(Debug)]
struct LocalCall {
    id: CallId,
    owner: TextChannelOwner,
    places: HashMap<CallParticipantId, Place>,
}

/// A participant's place in a call, listed while it has a media connection.
#[derive(Debug)]
struct Place {
    user_ref: UserRef,
    streams: Option<Vec<CallStream>>,
    /// When a place without a media connection is given up
    expires_at: Instant,
}

impl Inner {
    fn channel_call(
        &mut self,
        text_channel_ref: TextChannelRef,
    ) -> ChannelCall {
        let now = OffsetDateTime::now_utc().unix_timestamp_nanos() / 1000;
        self.revision = (now as u64).max(self.revision + 1);
        let call = self.calls.get(&text_channel_ref.id).and_then(|call| {
            let mut participants: Vec<_> = call
                .places
                .iter()
                .filter_map(|(&id, place)| {
                    Some(CallParticipant {
                        id,
                        user_ref: place.user_ref.clone(),
                        streams: place.streams.clone()?,
                    })
                })
                .collect();
            participants.sort_by_key(|participant| participant.id);
            Some(Call {
                id: call.id,
                sfu_id: self.sfu.as_ref()?.0,
                participants,
            })
        });
        ChannelCall {
            text_channel_ref,
            revision: self.revision,
            call,
        }
    }

    fn send(&self, message: HostToSfu) -> ApiResult<()> {
        self.sfu
            .as_ref()
            .and_then(|(_, sfu)| sfu.send(message).ok())
            .ok_or_else(unavailable)
    }

    /// The channel and place of a participant, if it is this user's.
    fn place_of(
        &mut self,
        channel_id: TextChannelId,
        participant_id: CallParticipantId,
        user_ref: &UserRef,
    ) -> ApiResult<&mut Place> {
        self.calls
            .get_mut(&channel_id)
            .and_then(|call| call.places.get_mut(&participant_id))
            .filter(|place| place.user_ref == *user_ref)
            .ok_or(ApiError::NotFound)
    }
}

fn unavailable() -> ApiError {
    ApiError::Internal("Calls are unavailable on this host".into())
}

/// Handles a request about a channel's call, on the host that owns it. The
/// caller has checked that the user is a member of the channel's owner.
pub async fn handle(
    state: &AppState,
    session: &Session,
    text_channel_ref: &TextChannelRef,
    call_request: CallRequest,
) -> ApiResult<CallReply> {
    if let Locality::Remote(host) =
        state.config.locality(&text_channel_ref.host)
    {
        return federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::Calls {
                text_channel_id: text_channel_ref.id,
                call_request,
            },
            FederationWsReply::Calls(reply) => reply
        );
    }
    let channel_id = text_channel_ref.id;
    let user_ref = session
        .user_ref
        .clone()
        .ok_or_else(|| ApiError::AuthError("Only users join calls".into()))?;
    match call_request {
        CallRequest::Get => {
            let mut inner = state.calls.0.lock().unwrap();
            Ok(CallReply::Call(
                inner.channel_call(text_channel_ref.clone()),
            ))
        }
        CallRequest::Join { participant_id } => {
            let owner = queries::channels::get_owner_by_text_channel(
                &state.db_pool,
                channel_id,
            )
            .await?;
            let mut inner = state.calls.0.lock().unwrap();
            let sfu_id = inner.sfu.as_ref().ok_or_else(unavailable)?.0;
            let now = Instant::now();
            let call =
                inner.calls.entry(channel_id).or_insert_with(|| LocalCall {
                    id: Uuid::new_v4(),
                    owner,
                    places: HashMap::new(),
                });
            call.places.retain(|_, place| {
                place.streams.is_some() || place.expires_at > now
            });
            let participant_id = participant_id
                .filter(|id| {
                    call.places
                        .get(id)
                        .is_some_and(|place| place.user_ref == user_ref)
                })
                .unwrap_or_else(Uuid::new_v4);
            let place =
                call.places.entry(participant_id).or_insert_with(|| Place {
                    user_ref: user_ref.clone(),
                    streams: None,
                    expires_at: now,
                });
            place.expires_at = now + JOIN_TIMEOUT;
            let call_id = call.id;
            let iat = OffsetDateTime::now_utc().unix_timestamp();
            let join_token = jsonwebtoken::encode(
                &Header::new(Algorithm::EdDSA),
                &CallJoinClaims {
                    iss: state.config.public_host().to_string(),
                    aud: sfu_id.to_string(),
                    sub: user_ref.to_string(),
                    call_id,
                    participant_id,
                    jti: Uuid::new_v4(),
                    iat,
                    exp: iat + JOIN_TIMEOUT.as_secs() as i64,
                },
                &state.key_manager.private_key,
            )
            .map_err(|error| ApiError::Internal(error.to_string()))?;
            Ok(CallReply::Joined {
                call: inner.channel_call(text_channel_ref.clone()),
                participant_id,
                join_token,
            })
        }
        CallRequest::Negotiate {
            participant_id,
            join_token,
            offer,
            receive,
        } => {
            let (reply, answer) = oneshot::channel();
            {
                let mut inner = state.calls.0.lock().unwrap();
                inner.place_of(channel_id, participant_id, &user_ref)?;
                inner.next_request += 1;
                let request = inner.next_request;
                inner.send(HostToSfu::Negotiate {
                    request,
                    participant_id,
                    join_token,
                    offer,
                    receive,
                })?;
                inner.requests.insert(request, reply);
            }
            let answer = tokio::time::timeout(SFU_TIMEOUT, answer)
                .await
                .map_err(|_| unavailable())?
                .map_err(|_| unavailable())?
                .map_err(ApiError::BadRequest)?;
            Ok(CallReply::Answer { answer })
        }
        CallRequest::Leave { participant_id } => {
            let mut inner = state.calls.0.lock().unwrap();
            inner.place_of(channel_id, participant_id, &user_ref)?;
            inner.send(HostToSfu::Remove { participant_id })?;
            Ok(CallReply::Left)
        }
    }
}

/// Removes a user from the calls they can no longer be in, once they left a
/// server or DM channel.
pub async fn recheck(state: &AppState, user_ref: &UserRef) -> ApiResult<()> {
    let owners: HashSet<_> = queries::memberships::get_local_owners_for_user(
        &*state.db_pool,
        user_ref,
    )
    .await?
    .into_iter()
    .collect();
    let mut inner = state.calls.0.lock().unwrap();
    let removed: Vec<_> = inner
        .calls
        .values()
        .filter(|call| !owners.contains(&call.owner))
        .flat_map(|call| &call.places)
        .filter(|(_, place)| place.user_ref == *user_ref)
        .map(|(&participant_id, _)| participant_id)
        .collect();
    for participant_id in removed {
        // Without its place, a token that wasn't used yet is no use either.
        for call in inner.calls.values_mut() {
            if let Some(place) = call.places.get_mut(&participant_id)
                && place.streams.is_none()
            {
                call.places.remove(&participant_id);
            }
        }
        let _ = inner.send(HostToSfu::Remove { participant_id });
    }
    Ok(())
}

/// Tells the members of a channel's server or DM channel who is in its call.
async fn fan_out(state: &AppState, channel_id: TextChannelId) -> ApiResult<()> {
    let (owner, call) = {
        let mut inner = state.calls.0.lock().unwrap();
        let Some(local) = inner.calls.get(&channel_id) else {
            return Ok(());
        };
        let owner = local.owner;
        if local.places.is_empty() {
            inner.calls.remove(&channel_id);
        }
        (
            owner,
            inner.channel_call(state.config.local_ref(channel_id)),
        )
    };
    let mut local = Vec::new();
    let mut hosts = HashSet::new();
    for member in
        queries::memberships::get_local_members_of(&*state.db_pool, owner)
            .await?
    {
        if state.config.locality(&member.host).is_local() {
            local.push(member);
        } else {
            hosts.insert(member.host);
        }
    }
    let update = ClientWsUpdate::CallUpdated(call.clone());
    state
        .client_ws_manager
        .send_update_to_users(&local, update)
        .await;
    for host in hosts {
        let update = FederationWsUpdate::CallUpdated {
            owner,
            call: call.clone(),
        };
        state
            .federation_ws_manager
            .send_update_if_connected(&host, update)
            .await;
    }
    Ok(())
}

/// The SFU connects here, whether it is this host's child process or, later,
/// on another machine.
pub async fn sfu_ws(
    State(state): State<AppState>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let secret = state.calls.0.lock().unwrap().secret.clone();
    let given = headers.get("authorization").and_then(|v| v.to_str().ok());
    if secret.is_empty() || given != Some(&format!("Bearer {secret}")) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    upgrade.on_upgrade(move |socket| sfu_connection(state, socket))
}

async fn sfu_connection(state: AppState, socket: WebSocket) {
    let (mut sink, mut stream) = socket.split();
    let (sender, mut receiver) = mpsc::unbounded_channel::<HostToSfu>();
    tokio::spawn(async move {
        while let Some(message) = receiver.recv().await {
            let json = serde_json::to_string(&message).expect("valid JSON");
            if sink.send(Message::text(json)).await.is_err() {
                break;
            }
        }
    });
    let mut connected_id = None;
    while let Some(Ok(message)) = stream.next().await {
        let Message::Text(text) = message else {
            continue;
        };
        let Ok(message) = serde_json::from_str::<SfuToHost>(&text) else {
            log::warn!("Ignoring an unknown message from the SFU");
            continue;
        };
        let changed = match message {
            SfuToHost::Hello { sfu_id } => {
                log::info!("SFU {sfu_id} connected");
                connected_id = Some(sfu_id);
                let _ = sender.send(HostToSfu::Welcome {
                    public_key: state.key_manager.public_jwk.x.clone(),
                });
                let mut inner = state.calls.0.lock().unwrap();
                inner.sfu = Some((sfu_id, sender.clone()));
                // Everyone in a call has to connect to the new SFU
                inner.calls.keys().copied().collect()
            }
            SfuToHost::Negotiated { request, result } => {
                let mut inner = state.calls.0.lock().unwrap();
                if let Some(reply) = inner.requests.remove(&request) {
                    let _ = reply.send(result);
                }
                Vec::new()
            }
            SfuToHost::Connected {
                participant_id,
                streams,
            } => {
                let mut inner = state.calls.0.lock().unwrap();
                let place = inner.calls.iter_mut().find_map(|(id, call)| {
                    Some((*id, call.places.get_mut(&participant_id)?))
                });
                match place {
                    Some((channel_id, place)) => {
                        place.streams = Some(streams);
                        vec![channel_id]
                    }
                    // Lost access between getting a token and using it
                    None => {
                        let _ =
                            sender.send(HostToSfu::Remove { participant_id });
                        Vec::new()
                    }
                }
            }
            SfuToHost::Disconnected { participant_id } => {
                let mut inner = state.calls.0.lock().unwrap();
                let mut changed = Vec::new();
                for (channel_id, call) in &mut inner.calls {
                    if call.places.remove(&participant_id).is_some() {
                        changed.push(*channel_id);
                    }
                }
                changed
            }
        };
        for channel_id in changed {
            if let Err(error) = fan_out(&state, channel_id).await {
                log::warn!("Failed sending a call: {error}");
            }
        }
    }
    let mut inner = state.calls.0.lock().unwrap();
    if inner.sfu.as_ref().map(|(id, _)| *id) == connected_id {
        log::warn!("The SFU disconnected");
        inner.sfu = None;
        inner.requests.clear();
        // Participants keep their places for as long as a token lasts
        for call in inner.calls.values_mut() {
            for place in call.places.values_mut() {
                place.streams = None;
                place.expires_at = Instant::now() + JOIN_TIMEOUT;
            }
        }
    }
}

/// Runs the local SFU as a child process, starting it again if it stops.
pub async fn run_local_sfu(state: AppState, media_addr: String) {
    loop {
        let secret = Uuid::new_v4().simple().to_string();
        state.calls.0.lock().unwrap().secret = secret.clone();
        if let Err(error) = run_sfu_once(&state, &media_addr, &secret).await {
            log::error!("Failed running the SFU: {error}");
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

async fn run_sfu_once(
    state: &AppState,
    media_addr: &str,
    secret: &str,
) -> std::io::Result<()> {
    let mut child = tokio::process::Command::new(std::env::current_exe()?)
        .arg("sfu")
        .stdin(Stdio::piped())
        .kill_on_drop(true)
        .spawn()?;
    let url = format!("ws://127.0.0.1:{}/internal/sfu", state.config.bind_port);
    // Over stdin, since other users can see arguments. The SFU stops when
    // stdin closes, so it never outlives this process.
    let mut stdin = child.stdin.take().expect("stdin is piped");
    stdin
        .write_all(format!("{url}\n{secret}\n{media_addr}\n").as_bytes())
        .await?;
    let status = child.wait().await?;
    log::warn!("The SFU stopped: {status}");
    drop(stdin);
    Ok(())
}
