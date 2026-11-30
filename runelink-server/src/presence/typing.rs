//! Typing indicators: which users are typing in which text channels.
//!
//! A client sends the full list of text channels its user is typing in
//! whenever it changes and on a heartbeat, and decides itself when its user
//! stops typing in one. The user's home host forgets a connection's list once
//! its heartbeat stops, merges the lists of the user's connections, and sends
//! each channel's host the user's channels there. A channel's host sends the
//! users typing in it to the members of its server or DM channel whenever
//! they change: to its own users directly, and to other hosts' users through
//! their home hosts, which keep the lists for their users who connect later.
//!
//! Hosts send each other only changes, and trust what they heard over a
//! connection that stayed up. Whenever a host connects to a peer, or one of
//! its connections to the peer closes, it asks the peer for what it should
//! know, which replaces what it heard before.

use std::collections::{HashMap, HashSet, hash_map::Entry};

use log::warn;
use runelink_types::{
    capability::Capability,
    channel::{
        TextChannelId, TextChannelOwner, TextChannelOwnerRef, TextChannelRef,
    },
    host::Host,
    presence::{
        ChannelTyping, MAX_TYPING_CHANNELS, OwnedChannelTyping, TYPING_TIMEOUT,
        TypingSnapshot, UserTyping,
    },
    user::UserRef,
    ws::{
        ClientWsUpdate, FederationWsReply, FederationWsRequest,
        FederationWsUpdate,
    },
};
use tokio::time::Instant;

use super::{Event, REQUEST_TIMEOUT};
use crate::{error::ApiResult, ids::ConnId, queries, state::AppState};

/// The most channels with someone typing that a peer may have this host keep,
/// so that a misbehaving peer can't make it keep unbounded data.
const MAX_CACHED_CHANNELS_PER_HOST: usize = 1000;

/// What the presence task keeps for typing indicators.
#[derive(Default)]
pub(super) struct Typing {
    /// The channels each local user's connection last said they are typing
    /// in, until its heartbeat stops.
    connections: HashMap<ConnId, Connection>,
    /// The channels each local user is typing in on each host, as last sent
    /// there.
    sent: HashMap<UserRef, HashMap<Host, HashSet<TextChannelId>>>,
    /// The users typing in local text channels.
    local: HashMap<TextChannelId, Channel>,
    /// The local text channels each user is typing in.
    by_user: HashMap<UserRef, HashSet<TextChannelId>>,
    /// The users typing in the text channels of remote servers and DM
    /// channels that local users are in, as their hosts last said.
    remote: HashMap<TextChannelRef, Channel>,
    /// The latest request for what each peer knows, by its host.
    requests: HashMap<Host, TypingRequest>,
    next_timer: u64,
    next_request: u64,
}

/// A request for what a peer knows about typing.
struct TypingRequest {
    request: u64,
    /// What the peer sent meanwhile, which is newer than the reply.
    user_refs: HashSet<UserRef>,
    text_channel_refs: HashSet<TextChannelRef>,
}

struct Connection {
    user_ref: UserRef,
    text_channel_refs: HashSet<TextChannelRef>,
    updated_at: Instant,
    /// The timer that ends the connection's typing, so that one left from
    /// an earlier entry for the same connection stops.
    timer: u64,
}

struct Channel {
    owner: TextChannelOwner,
    user_refs: HashSet<UserRef>,
}

impl Channel {
    fn typing(&self, text_channel_ref: TextChannelRef) -> ChannelTyping {
        let mut user_refs = self.user_refs.iter().cloned().collect::<Vec<_>>();
        // So that clients can list them in a stable order
        user_refs.sort_by(|a, b| (&a.host, &a.name).cmp(&(&b.host, &b.name)));
        ChannelTyping {
            text_channel_ref,
            user_refs,
        }
    }
}

/// Logs a failure that shouldn't stop the rest of a change.
fn log_failure(result: ApiResult<()>) {
    if let Err(error) = result {
        warn!("Failed handling a typing change: {error}");
    }
}

impl Typing {
    /// A local user's connection said which channels they are typing in.
    pub(super) async fn updated(
        &mut self,
        state: &AppState,
        conn_id: ConnId,
        user_ref: UserRef,
        channels: Vec<TextChannelRef>,
    ) {
        let channels = channels.into_iter().collect::<HashSet<_>>();
        // Only from the user's own connections, which the presence task
        // checks, and forgets a connection before it can be someone else's
        if let Some(conn) = self.connections.get_mut(&conn_id) {
            conn.updated_at = Instant::now();
            // A heartbeat
            if conn.text_channel_refs == channels {
                return;
            }
            conn.text_channel_refs = channels;
        } else if channels.is_empty() {
            return;
        } else {
            self.next_timer += 1;
            let timer = self.next_timer;
            start_timer(state, conn_id, timer, TYPING_TIMEOUT);
            self.connections.insert(
                conn_id,
                Connection {
                    user_ref: user_ref.clone(),
                    text_channel_refs: channels,
                    updated_at: Instant::now(),
                    timer,
                },
            );
        }
        self.sync(state, &user_ref, None).await;
    }

    /// A connection's timer ended, which ends its typing unless it sent its
    /// channels since.
    pub(super) async fn timer_ended(
        &mut self,
        state: &AppState,
        conn_id: ConnId,
        timer: u64,
    ) {
        let Some(conn) = self.connections.get(&conn_id) else {
            return;
        };
        if conn.timer != timer {
            return;
        }
        let elapsed = conn.updated_at.elapsed();
        if elapsed < TYPING_TIMEOUT {
            start_timer(state, conn_id, timer, TYPING_TIMEOUT - elapsed);
            return;
        }
        self.disconnected(state, conn_id).await;
    }

    /// A connection closed or stopped being authenticated as its user.
    pub(super) async fn disconnected(
        &mut self,
        state: &AppState,
        conn_id: ConnId,
    ) {
        if let Some(conn) = self.connections.remove(&conn_id) {
            self.sync(state, &conn.user_ref, None).await;
        }
    }

    /// Sends the hosts of the channels a local user is typing in, or was,
    /// what changed there, and `resend` what it should know even if that
    /// didn't change.
    async fn sync(
        &mut self,
        state: &AppState,
        user_ref: &UserRef,
        resend: Option<&Host>,
    ) {
        let mut channels = self
            .connections
            .values()
            .filter(|conn| conn.user_ref == *user_ref)
            .flat_map(|conn| conn.text_channel_refs.iter().cloned())
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        // Only hosts of the user's servers and DM channels hear that they are
        // typing. If they can't be looked up, the user's channels here still
        // change.
        if channels
            .iter()
            .any(|channel| !state.config.locality(&channel.host).is_local())
        {
            let hosts = queries::memberships::get_remote_hosts_for_user(
                &*state.db_pool,
                user_ref,
            )
            .await
            .unwrap_or_else(|error| {
                warn!("Failed looking up a typing user's hosts: {error}");
                Vec::new()
            });
            channels.retain(|channel| {
                state.config.locality(&channel.host).is_local()
                    || hosts.contains(&channel.host)
            });
        }
        // Each connection may list the most channels, but so may the user.
        channels.sort_by_key(|channel| {
            (channel.host.clone(), channel.id.as_uuid())
        });
        channels.truncate(MAX_TYPING_CHANNELS);
        let mut wanted = HashMap::<Host, HashSet<TextChannelId>>::new();
        for channel in channels {
            wanted.entry(channel.host).or_default().insert(channel.id);
        }
        let sent = if wanted.is_empty() {
            self.sent.remove(user_ref)
        } else {
            self.sent.insert(user_ref.clone(), wanted.clone())
        }
        .unwrap_or_default();
        let empty = HashSet::new();
        for host in sent.keys().chain(wanted.keys()).collect::<HashSet<_>>() {
            let channels = wanted.get(host).unwrap_or(&empty);
            if channels != sent.get(host).unwrap_or(&empty)
                || resend == Some(host)
            {
                log_failure(
                    self.send_user_channels(state, user_ref, host, channels)
                        .await,
                );
            }
        }
    }

    /// Sends a channel's host the channels there that a local user is typing
    /// in, applying them directly if it is this host.
    async fn send_user_channels(
        &mut self,
        state: &AppState,
        user_ref: &UserRef,
        host: &Host,
        channels: &HashSet<TextChannelId>,
    ) -> ApiResult<()> {
        if state.config.locality(host).is_local() {
            return self.apply(state, user_ref, channels.clone()).await;
        }
        state
            .federation_ws_manager
            .send_update_if_connected(
                host,
                FederationWsUpdate::PresenceTypingUpdated(UserTyping {
                    user_ref: user_ref.clone(),
                    text_channel_ids: channels.iter().copied().collect(),
                }),
            )
            .await;
        Ok(())
    }

    /// A remote user's home host said which channels here they are typing in.
    pub(super) async fn home_updated(
        &mut self,
        state: &AppState,
        typing: UserTyping,
    ) -> ApiResult<()> {
        let UserTyping {
            user_ref,
            text_channel_ids,
        } = typing;
        if let Some(snapshot) = self.requests.get_mut(&user_ref.host) {
            snapshot.user_refs.insert(user_ref.clone());
        }
        self.apply(state, &user_ref, text_channel_ids.into_iter().collect())
            .await
    }

    /// Replaces the local channels a user is typing in, leaving out those
    /// that don't exist or aren't in their servers or DM channels, and tells
    /// the members of each server or DM channel whose channels changed. A
    /// user said to be typing in too many channels stops typing.
    async fn apply(
        &mut self,
        state: &AppState,
        user_ref: &UserRef,
        channels: HashSet<TextChannelId>,
    ) -> ApiResult<()> {
        let mut typing = HashMap::new();
        if channels.len() > MAX_TYPING_CHANNELS {
            warn!(
                "Ending typing of {user_ref}, said to be in too many channels"
            );
        } else if !channels.is_empty() {
            let db_pool = &*state.db_pool;
            let owners = queries::memberships::get_local_owners_for_user(
                db_pool, user_ref,
            )
            .await?
            .into_iter()
            .collect::<HashSet<_>>();
            let channels = channels.into_iter().collect::<Vec<_>>();
            for (channel_id, owner) in
                queries::channels::get_owners_by_text_channels(
                    db_pool, &channels,
                )
                .await?
            {
                if owners.contains(&owner) {
                    typing.insert(channel_id, owner);
                }
            }
        }
        let previous = self.by_user.remove(user_ref).unwrap_or_default();
        let mut changed = Vec::new();
        for channel_id in &previous {
            if !typing.contains_key(channel_id)
                && let Some(channel) = self.local.get_mut(channel_id)
            {
                channel.user_refs.remove(user_ref);
                changed.push(*channel_id);
            }
        }
        for (&channel_id, &owner) in &typing {
            if !previous.contains(&channel_id) {
                self.local
                    .entry(channel_id)
                    .or_insert_with(|| Channel {
                        owner,
                        user_refs: HashSet::new(),
                    })
                    .user_refs
                    .insert(user_ref.clone());
                changed.push(channel_id);
            }
        }
        if !typing.is_empty() {
            self.by_user
                .insert(user_ref.clone(), typing.into_keys().collect());
        }
        for channel_id in changed {
            log_failure(self.fan_out(state, channel_id).await);
        }
        Ok(())
    }

    /// Sends who is typing in a local channel to the members of its server or
    /// DM channel, forgetting the channel once no one is.
    async fn fan_out(
        &mut self,
        state: &AppState,
        channel_id: TextChannelId,
    ) -> ApiResult<()> {
        let Some(channel) = self.local.get(&channel_id) else {
            return Ok(());
        };
        let owner = channel.owner;
        let typing = channel.typing(state.config.local_ref(channel_id));
        if channel.user_refs.is_empty() {
            self.local.remove(&channel_id);
        }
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
        state
            .client_ws_manager
            .send_update_to_users(
                &local,
                ClientWsUpdate::PresenceTypingUpdated(typing.clone()),
            )
            .await;
        // Their home hosts keep connected to this host for presence
        // statuses, and are sent it again when they reconnect.
        for host in hosts {
            state
                .federation_ws_manager
                .send_update_if_connected(
                    &host,
                    FederationWsUpdate::PresenceTypingRelayed(
                        OwnedChannelTyping {
                            owner,
                            typing: typing.clone(),
                        },
                    ),
                )
                .await;
        }
        Ok(())
    }

    /// A server's or DM channel's host said who is typing in one of its
    /// channels.
    pub(super) async fn relayed(
        &mut self,
        state: &AppState,
        owner: TextChannelOwner,
        typing: ChannelTyping,
    ) -> ApiResult<()> {
        let host = &typing.text_channel_ref.host;
        let members = queries::memberships::get_remote_members_of(
            &state.db_pool,
            &TextChannelOwnerRef::new(host.clone(), owner),
        )
        .await?;
        // Only for servers and DM channels that local users are in
        if members.is_empty() {
            self.remote.remove(&typing.text_channel_ref);
            return Ok(());
        }
        let text_channel_ref = typing.text_channel_ref.clone();
        if typing.user_refs.is_empty() {
            self.remote.remove(&text_channel_ref);
        } else if !self.remote.contains_key(&typing.text_channel_ref)
            && self
                .remote
                .keys()
                .filter(|channel_ref| channel_ref.host == *host)
                .count()
                >= MAX_CACHED_CHANNELS_PER_HOST
        {
            warn!("Ignoring typing from {host}, which has too many channels");
            return Ok(());
        } else {
            self.remote.insert(
                typing.text_channel_ref.clone(),
                Channel {
                    owner,
                    user_refs: typing.user_refs.iter().cloned().collect(),
                },
            );
        }
        // Newer than a pending reply from its host
        if let Some(snapshot) = self.requests.get_mut(host) {
            snapshot.text_channel_refs.insert(text_channel_ref.clone());
        }
        // As kept, without duplicates and in a stable order
        let typing = match self.remote.get(&text_channel_ref) {
            Some(channel) => channel.typing(text_channel_ref),
            None => ChannelTyping {
                text_channel_ref,
                user_refs: Vec::new(),
            },
        };
        state
            .client_ws_manager
            .send_update_to_users(
                members,
                ClientWsUpdate::PresenceTypingUpdated(typing),
            )
            .await;
        Ok(())
    }

    /// Sends a new connection who is typing in the servers and DM channels
    /// its user is in.
    pub(super) async fn connected(
        &self,
        state: &AppState,
        conn_id: ConnId,
        user_ref: &UserRef,
    ) -> ApiResult<()> {
        let clients = &state.client_ws_manager;
        if (self.local.is_empty() && self.remote.is_empty())
            || !clients.supports(conn_id, Capability::PresenceTyping).await
        {
            return Ok(());
        }
        let db_pool = &*state.db_pool;
        let local_owners =
            queries::memberships::get_local_owners_for_user(db_pool, user_ref)
                .await?
                .into_iter()
                .collect::<HashSet<_>>();
        let remote_owners =
            queries::memberships::get_remote_owner_refs_for_user(
                db_pool, user_ref,
            )
            .await?
            .into_iter()
            .collect::<HashSet<_>>();
        let local = self
            .local
            .iter()
            .filter(|(_, channel)| local_owners.contains(&channel.owner))
            .map(|(&channel_id, channel)| {
                channel.typing(state.config.local_ref(channel_id))
            });
        let remote = self
            .remote
            .iter()
            .filter(|(channel_ref, channel)| {
                remote_owners.contains(&TextChannelOwnerRef::new(
                    channel_ref.host.clone(),
                    channel.owner,
                ))
            })
            .map(|(channel_ref, channel)| channel.typing(channel_ref.clone()));
        for typing in local.chain(remote) {
            clients
                .send_update_to_connection_as(
                    conn_id,
                    user_ref,
                    ClientWsUpdate::PresenceTypingUpdated(typing),
                )
                .await;
        }
        Ok(())
    }

    /// A user joined a local server or DM channel, or a local user joined a
    /// remote one. They are sent who is typing in its channels, and the
    /// channels they were already typing in there are checked again.
    pub(super) async fn joined(
        &mut self,
        state: &AppState,
        user_ref: &UserRef,
        owner_ref: &TextChannelOwnerRef,
    ) {
        let is_local_user = state.config.locality(&user_ref.host).is_local();
        if state.config.locality(&owner_ref.host).is_local() {
            // Not once they left again, which may have been handled first.
            match queries::memberships::get_local_owners_for_user(
                &*state.db_pool,
                user_ref,
            )
            .await
            {
                Ok(owners) if owners.contains(&owner_ref.id) => {}
                Ok(_) => return,
                Err(error) => return log_failure(Err(error)),
            }
            for (&channel_id, channel) in &self.local {
                if channel.owner != owner_ref.id {
                    continue;
                }
                let typing = channel.typing(state.config.local_ref(channel_id));
                if is_local_user {
                    state
                        .client_ws_manager
                        .send_update_to_users(
                            [user_ref],
                            ClientWsUpdate::PresenceTypingUpdated(typing),
                        )
                        .await;
                } else {
                    // Its other members there may hear it twice.
                    state
                        .federation_ws_manager
                        .send_update_if_connected(
                            &user_ref.host,
                            FederationWsUpdate::PresenceTypingRelayed(
                                OwnedChannelTyping {
                                    owner: owner_ref.id,
                                    typing,
                                },
                            ),
                        )
                        .await;
                }
            }
        } else if is_local_user {
            // What was cached for it may have gone stale if no local user was
            // left in it, and its host sends it again.
            self.forget_remote(owner_ref);
        }
        // Channels in servers and DM channels they weren't in were left out,
        // so the host is sent their channels there again.
        if is_local_user {
            self.sync(state, user_ref, Some(&owner_ref.host)).await;
        }
    }

    /// A local user left a remote DM channel, or it was deleted. Once no local
    /// user is in it, who is typing in it is forgotten, so that it no longer
    /// counts toward its host's limit.
    pub(super) async fn left_remote(
        &mut self,
        state: &AppState,
        owner_ref: &TextChannelOwnerRef,
    ) -> ApiResult<()> {
        if queries::memberships::get_remote_members_of(
            &state.db_pool,
            owner_ref,
        )
        .await?
        .is_empty()
        {
            self.forget_remote(owner_ref);
        }
        Ok(())
    }

    /// Forgets who is typing in a remote server's or DM channel's channels.
    fn forget_remote(&mut self, owner_ref: &TextChannelOwnerRef) {
        self.remote.retain(|channel_ref, channel| {
            channel_ref.host != owner_ref.host || channel.owner != owner_ref.id
        });
    }

    /// A user left a local server or DM channel, or a remote user was
    /// deleted, so they stop typing in the channels they can no longer be in.
    pub(super) async fn left(
        &mut self,
        state: &AppState,
        user_ref: &UserRef,
    ) -> ApiResult<()> {
        match self.by_user.get(user_ref).cloned() {
            Some(channels) => self.apply(state, user_ref, channels).await,
            None => Ok(()),
        }
    }

    /// Asks a peer for what it knows, since it may have changed while they
    /// were disconnected, or been lost with a connection that closed.
    pub(super) async fn resync(&mut self, state: &AppState, host: &Host) {
        let peers = &state.federation_ws_manager;
        if !peers.is_connected(host).await
            || !peers.host_supports(host, Capability::PresenceTyping).await
        {
            return;
        }
        self.next_request += 1;
        let request = self.next_request;
        self.requests.insert(
            host.clone(),
            TypingRequest {
                request,
                user_refs: HashSet::new(),
                text_channel_refs: HashSet::new(),
            },
        );
        let state = state.clone();
        let host = host.clone();
        tokio::spawn(async move {
            let reply = state
                .federation_ws_manager
                .send_request_if_connected(
                    &host,
                    None,
                    FederationWsRequest::PresenceTypingGet,
                    REQUEST_TIMEOUT,
                )
                .await;
            // A failed request forgets what the peer said, which may be
            // stale, rather than keep it.
            let snapshot = match reply {
                Ok(reply) if !reply.is_owned_by(&host) => {
                    warn!("{host} replied with typing of another host");
                    TypingSnapshot::default()
                }
                Ok(FederationWsReply::PresenceTypingGet(snapshot)) => snapshot,
                Ok(_) => {
                    warn!("Unexpected typing reply from {host}");
                    TypingSnapshot::default()
                }
                Err(error) => {
                    warn!("Could not get typing from {host}: {error}");
                    TypingSnapshot::default()
                }
            };
            state.presence.send(Event::TypingSnapshotReceived {
                host,
                request,
                snapshot,
            });
        });
    }

    /// A peer's reply to [`Self::resync`], which replaces what it said
    /// before, except for what it sent meanwhile.
    pub(super) async fn snapshot_received(
        &mut self,
        state: &AppState,
        host: Host,
        request: u64,
        snapshot: TypingSnapshot,
    ) {
        // Not a reply to a request that another replaced
        let Entry::Occupied(pending) = self.requests.entry(host.clone()) else {
            return;
        };
        if pending.get().request != request {
            return;
        }
        let pending = pending.remove();
        let TypingSnapshot { users, channels } = snapshot;
        // Its users in local channels
        let mut users = users
            .into_iter()
            .map(|typing| {
                (
                    typing.user_ref,
                    typing.text_channel_ids.into_iter().collect(),
                )
            })
            .collect::<HashMap<_, HashSet<_>>>();
        for user_ref in self.by_user.keys() {
            if user_ref.host == host {
                users.entry(user_ref.clone()).or_default();
            }
        }
        for (user_ref, channels) in users {
            if !pending.user_refs.contains(&user_ref) {
                log_failure(self.apply(state, &user_ref, channels).await);
            }
        }
        // Who is typing in its channels, which are sent to local users only
        // where that changed
        let mut channels = channels
            .into_iter()
            .map(|channel| (channel.typing.text_channel_ref.clone(), channel))
            .collect::<HashMap<_, _>>();
        for (channel_ref, channel) in &self.remote {
            if channel_ref.host == host && !channels.contains_key(channel_ref) {
                channels.insert(
                    channel_ref.clone(),
                    OwnedChannelTyping {
                        owner: channel.owner,
                        typing: ChannelTyping {
                            text_channel_ref: channel_ref.clone(),
                            user_refs: Vec::new(),
                        },
                    },
                );
            }
        }
        // Stops first, which make room in the cache for starts
        let mut channels = channels.into_iter().collect::<Vec<_>>();
        channels
            .sort_by_key(|(_, channel)| !channel.typing.user_refs.is_empty());
        for (channel_ref, channel) in channels {
            let user_refs = channel
                .typing
                .user_refs
                .iter()
                .cloned()
                .collect::<HashSet<_>>();
            let unchanged = match self.remote.get(&channel_ref) {
                Some(known) => known.user_refs == user_refs,
                None => user_refs.is_empty(),
            };
            if !unchanged && !pending.text_channel_refs.contains(&channel_ref) {
                log_failure(
                    self.relayed(state, channel.owner, channel.typing).await,
                );
            }
        }
    }

    /// What this host knows that a peer should: the channels on it that
    /// local users are typing in, and who is typing in the channels of local
    /// servers and DM channels that its users are in.
    pub(super) async fn snapshot_for(
        &self,
        state: &AppState,
        host: &Host,
    ) -> ApiResult<TypingSnapshot> {
        let users = self
            .sent
            .iter()
            .filter_map(|(user_ref, sent)| {
                sent.get(host).map(|channels| UserTyping {
                    user_ref: user_ref.clone(),
                    text_channel_ids: channels.iter().copied().collect(),
                })
            })
            .collect();
        let mut by_owner =
            HashMap::<TextChannelOwner, Vec<TextChannelId>>::new();
        for (&channel_id, channel) in &self.local {
            by_owner.entry(channel.owner).or_default().push(channel_id);
        }
        let mut channels = Vec::new();
        for (owner, channel_ids) in by_owner {
            if queries::memberships::get_local_members_of(
                &*state.db_pool,
                owner,
            )
            .await?
            .iter()
            .any(|member| member.host == *host)
            {
                channels.extend(channel_ids.into_iter().map(|channel_id| {
                    OwnedChannelTyping {
                        owner,
                        typing: self.local[&channel_id]
                            .typing(state.config.local_ref(channel_id)),
                    }
                }));
            }
        }
        Ok(TypingSnapshot { users, channels })
    }

    /// A peer has no connection left, so its users stop typing in local
    /// channels, and no one is typing in its channels until it reconnects.
    pub(super) async fn peer_disconnected(
        &mut self,
        state: &AppState,
        host: &Host,
    ) {
        self.requests.remove(host);
        let users = self
            .by_user
            .keys()
            .filter(|user_ref| user_ref.host == *host)
            .cloned()
            .collect::<Vec<_>>();
        for user_ref in users {
            log_failure(self.apply(state, &user_ref, HashSet::new()).await);
        }
        let channels = self
            .remote
            .keys()
            .filter(|channel_ref| channel_ref.host == *host)
            .cloned()
            .collect::<Vec<_>>();
        for text_channel_ref in channels {
            // Forgotten even if its members can't be told
            let Some(channel) = self.remote.remove(&text_channel_ref) else {
                continue;
            };
            let typing = ChannelTyping {
                text_channel_ref,
                user_refs: Vec::new(),
            };
            log_failure(self.relayed(state, channel.owner, typing).await);
        }
    }
}

/// Ends a connection's typing after `delay` unless it sends its channels
/// again.
fn start_timer(
    state: &AppState,
    conn_id: ConnId,
    timer: u64,
    delay: std::time::Duration,
) {
    let presence = state.presence.clone();
    tokio::spawn(async move {
        tokio::time::sleep(delay).await;
        presence.send(Event::TypingTimerEnded { conn_id, timer });
    });
}
