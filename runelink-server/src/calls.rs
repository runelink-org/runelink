//! The calls in this host's voice channels, which exist only in memory. Like
//! presence, they are best effort and eventually correct, so they aren't
//! handled by the actors that order changes to stored data.
//!
//! Each participant has a place in a call, which starts reserved and is listed
//! once the SFU says that it has their media connection. So the SFU decides who
//! is in a call, and requests only who may be. A place outlives its connection
//! for as long as a new one is expected, which is when the participant asked
//! for another or the SFU stopped.
//!
//! What members see is always the whole call (see [`ChannelCall`]). One task
//! sends it whenever it changed, at most every [`SEND_INTERVAL`], so nobody can
//! make this host send more than that.

use std::{
    collections::{BTreeSet, HashMap},
    sync::{Arc, Mutex, MutexGuard},
    time::Duration,
};

use runelink_types::{
    call::{
        Call, CallId, CallParticipant, CallParticipantId, CallStream,
        ChannelCall, JOIN_TOKEN_LIFETIME, SfuId,
    },
    capability::Capability,
    channel::{
        ServerChannelId, TextChannelOwner, VoiceChannelId, VoiceChannelRef,
    },
    host::Host,
    server::ServerId,
    user::UserRef,
    ws::{ClientWsUpdate, FederationWsUpdate},
};
use time::OffsetDateTime;
use tokio::{sync::Notify, time::Instant};

use crate::{
    error::{ApiError, ApiResult},
    queries,
    sfu::{CONNECT_TIMEOUT, MediaEvent, SfuEvent, SfuEvents, SfuLink},
    state::AppState,
};

/// Everyone in a call is sent everyone else's audio, so the work for a call
/// grows with the square of this.
const MAX_PLACES_PER_CALL: usize = 32;
const MAX_PLACES_PER_HOST: usize = 256;
/// For the users of a peer together, since it can have as many as it likes
const MAX_PLACES_PER_PEER: usize = 128;
/// Each device a user is in a call from takes a place.
const MAX_PLACES_PER_USER: usize = 5;
/// How many requests about calls a user may send in each [`LIMIT_INTERVAL`].
/// Clients send a few to join, and then one each time others come or go.
const MAX_REQUESTS: u32 = 120;
const LIMIT_INTERVAL: Duration = Duration::from_secs(10);
/// How long a place is kept without a media connection. One can start as long
/// as the join token lasts, and then takes a moment to come up.
const RESERVED_FOR: Duration =
    JOIN_TOKEN_LIFETIME.saturating_add(CONNECT_TIMEOUT);
/// How long to wait after sending calls that changed. Each is sent to all
/// members of its server, and participants negotiate again.
const SEND_INTERVAL: Duration = Duration::from_millis(250);

/// The calls on this host.
#[derive(Clone, Debug)]
pub struct Calls {
    places: Arc<Mutex<Places>>,
    sfu: SfuLink,
    changed: Arc<Notify>,
}

/// Where a voice channel is, on this host
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VoiceChannelLocation {
    pub server_id: ServerId,
    pub channel_id: ServerChannelId,
    pub voice_channel_id: VoiceChannelId,
}

/// What a join token is for
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub call_id: CallId,
    pub sfu_id: SfuId,
    pub participant_id: CallParticipantId,
}

#[derive(Debug, Default)]
struct Places {
    /// The SFU that calls are on, while one is connected
    sfu_id: Option<SfuId>,
    calls: HashMap<VoiceChannelId, LocalCall>,
    /// The voice channels whose call changed since it was last sent, and the
    /// servers they are in
    changed: HashMap<VoiceChannelId, ServerId>,
    /// The newest one given to members, in microseconds since 1970
    revision: u64,
    /// The requests each user sent since a time
    requests: HashMap<UserRef, (Instant, u32)>,
}

#[derive(Debug)]
struct LocalCall {
    id: CallId,
    /// The last SFU that it was on
    sfu_id: SfuId,
    location: VoiceChannelLocation,
    /// In the order they joined
    places: Vec<Place>,
}

#[derive(Debug)]
struct Place {
    id: CallParticipantId,
    user_ref: UserRef,
    is_muted: bool,
    /// Whether members see it, once it had a media connection
    is_listed: bool,
    is_connected: bool,
    streams: Vec<CallStream>,
    /// Until when a new media connection is expected
    reserved_until: Option<Instant>,
}

impl Places {
    fn count_request(
        &mut self,
        user_ref: &UserRef,
        now: Instant,
    ) -> ApiResult<()> {
        let (since, count) =
            self.requests.entry(user_ref.clone()).or_insert((now, 0));
        if now - *since >= LIMIT_INTERVAL {
            (*since, *count) = (now, 0);
        }
        *count += 1;
        if *count > MAX_REQUESTS {
            return Err(ApiError::BadRequest(
                "Too many requests about calls, so try again later".into(),
            ));
        }
        Ok(())
    }

    /// Reserves a place for a user, or their place `participant_id` if they
    /// still have it.
    fn join(
        &mut self,
        host: &Host,
        location: VoiceChannelLocation,
        user_ref: &UserRef,
        participant_id: Option<CallParticipantId>,
        is_muted: bool,
        now: Instant,
    ) -> ApiResult<Reservation> {
        let sfu_id = self.sfu_id.ok_or_else(|| {
            ApiError::Internal("Calls are unavailable right now".into())
        })?;
        let reserved_until = Some(now + RESERVED_FOR);
        let voice_channel_id = location.voice_channel_id;
        let existing = self
            .calls
            .get_mut(&voice_channel_id)
            .and_then(|call| Some((call.id, call.place(participant_id?)?)))
            .filter(|(_, place)| place.user_ref == *user_ref);
        if let Some((call_id, place)) = existing {
            place.reserved_until = reserved_until;
            let participant_id = place.id;
            self.set_muted(voice_channel_id, participant_id, is_muted);
            return Ok(Reservation {
                call_id,
                sfu_id,
                participant_id,
            });
        }
        let users = || {
            let places = self.calls.values().flat_map(|call| &call.places);
            places.map(|place| &place.user_ref)
        };
        if users().filter(|user| *user == user_ref).count()
            >= MAX_PLACES_PER_USER
        {
            return Err(ApiError::Conflict(
                "You are in calls on too many devices".into(),
            ));
        }
        let from_peer = users().filter(|user| user.host == user_ref.host);
        if users().count() >= MAX_PLACES_PER_HOST
            || user_ref.host != *host
                && from_peer.count() >= MAX_PLACES_PER_PEER
        {
            return Err(ApiError::Conflict(
                "This host has no room for more people in calls".into(),
            ));
        }
        let call =
            self.calls
                .entry(voice_channel_id)
                .or_insert_with(|| LocalCall {
                    id: CallId::new(),
                    sfu_id,
                    location,
                    places: Vec::new(),
                });
        if call.places.len() >= MAX_PLACES_PER_CALL {
            return Err(ApiError::Conflict("The call is full".into()));
        }
        let participant_id = CallParticipantId::new();
        call.places.push(Place {
            id: participant_id,
            user_ref: user_ref.clone(),
            is_muted,
            is_listed: false,
            is_connected: false,
            streams: Vec::new(),
            reserved_until,
        });
        Ok(Reservation {
            call_id: call.id,
            sfu_id,
            participant_id,
        })
    }

    /// Allows a request about a place, unless it is another user's or they sent
    /// too many.
    fn check(
        &mut self,
        voice_channel_id: VoiceChannelId,
        participant_id: CallParticipantId,
        user_ref: &UserRef,
        now: Instant,
    ) -> ApiResult<()> {
        self.calls
            .get_mut(&voice_channel_id)
            .and_then(|call| call.place(participant_id))
            .filter(|place| place.user_ref == *user_ref)
            .ok_or(ApiError::NotFound)?;
        // Not before, since a peer could make up any number of users
        self.count_request(user_ref, now)
    }

    fn set_muted(
        &mut self,
        voice_channel_id: VoiceChannelId,
        participant_id: CallParticipantId,
        is_muted: bool,
    ) {
        if let Some(call) = self.calls.get_mut(&voice_channel_id)
            && let Some(place) = call.place(participant_id)
            && place.is_muted != is_muted
        {
            place.is_muted = is_muted;
            if place.is_listed {
                self.changed
                    .insert(voice_channel_id, call.location.server_id);
            }
        }
    }

    /// Removes the places that `is_removed` says, and calls without any left.
    /// Returns the places' IDs.
    fn remove(
        &mut self,
        mut is_removed: impl FnMut(&VoiceChannelLocation, &Place) -> bool,
    ) -> Vec<CallParticipantId> {
        let mut removed = Vec::new();
        self.calls.retain(|voice_channel_id, call| {
            call.places.retain(|place| {
                if !is_removed(&call.location, place) {
                    return true;
                }
                removed.push(place.id);
                if place.is_listed {
                    self.changed
                        .insert(*voice_channel_id, call.location.server_id);
                }
                false
            });
            !call.places.is_empty()
        });
        removed
    }

    /// Gives up the places that no media connection came for, and returns
    /// their IDs.
    fn expire(&mut self, now: Instant) -> Vec<CallParticipantId> {
        self.requests
            .retain(|_, (since, _)| now - *since < LIMIT_INTERVAL);
        self.remove(|_, place| {
            !place.is_connected
                && place.reserved_until.is_none_or(|until| until <= now)
        })
    }

    /// Notes what happened to the SFU. Returns the participants whom it
    /// shouldn't have.
    fn sfu_event(
        &mut self,
        event: SfuEvent,
        now: Instant,
    ) -> Vec<CallParticipantId> {
        match event {
            SfuEvent::Replaced(sfu_id) => {
                self.sfu_id = sfu_id;
                for (&voice_channel_id, call) in &mut self.calls {
                    for place in &mut call.places {
                        place.is_connected = false;
                        place.reserved_until = Some(now + RESERVED_FOR);
                    }
                    if let Some(sfu_id) = sfu_id {
                        call.sfu_id = sfu_id;
                        self.changed
                            .insert(voice_channel_id, call.location.server_id);
                    }
                }
            }
            SfuEvent::Media(MediaEvent::Connected {
                participant_id,
                streams,
                is_new,
            }) => {
                let found = self.calls.values_mut().find_map(|call| {
                    let location = call.location;
                    call.place(participant_id).map(|place| (location, place))
                });
                // They lost access after they sent their token
                let Some((location, place)) = found else {
                    return vec![participant_id];
                };
                // Not when only the streams changed, since the participant may
                // already have asked for the next connection
                if is_new {
                    place.reserved_until = None;
                }
                place.is_connected = true;
                place.is_listed = true;
                place.streams = streams;
                self.changed
                    .insert(location.voice_channel_id, location.server_id);
            }
            SfuEvent::Media(MediaEvent::Disconnected(participant_id)) => {
                let mut calls = self.calls.values_mut();
                if let Some(place) =
                    calls.find_map(|call| call.place(participant_id))
                {
                    place.is_connected = false;
                }
                // Unless they are already connecting again
                return self.expire(now);
            }
        }
        Vec::new()
    }

    fn next_revision(&mut self) -> u64 {
        let now = OffsetDateTime::now_utc().unix_timestamp_nanos() / 1000;
        self.revision = u64::try_from(now)
            .unwrap_or_default()
            .max(self.revision + 1);
        self.revision
    }

    /// What members see of a voice channel's call.
    fn channel_call(
        &self,
        host: &Host,
        voice_channel_id: VoiceChannelId,
        revision: u64,
    ) -> ChannelCall {
        let call = self.calls.get(&voice_channel_id).and_then(|call| {
            let participants: Vec<_> = call
                .places
                .iter()
                .filter(|place| place.is_listed)
                .map(|place| CallParticipant {
                    id: place.id,
                    user_ref: place.user_ref.clone(),
                    is_muted: place.is_muted,
                    streams: place.streams.clone(),
                })
                .collect();
            (!participants.is_empty()).then_some(Call {
                id: call.id,
                sfu_id: call.sfu_id,
                participants,
            })
        });
        ChannelCall {
            voice_channel_ref: VoiceChannelRef::new(
                host.clone(),
                voice_channel_id,
            ),
            revision,
            call,
        }
    }
}

impl LocalCall {
    fn place(&mut self, id: CallParticipantId) -> Option<&mut Place> {
        self.places.iter_mut().find(|place| place.id == id)
    }
}

impl Calls {
    pub fn new(sfu: SfuLink) -> Self {
        Self {
            places: Arc::default(),
            sfu,
            changed: Arc::default(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, Places> {
        self.places
            .lock()
            .expect("nothing panics while holding the lock")
    }

    /// Fails if a user sends too many requests.
    pub fn count_request(&self, user_ref: &UserRef) -> ApiResult<()> {
        self.lock().count_request(user_ref, Instant::now())
    }

    /// Reserves a place in a voice channel's call for one of the members of its
    /// server, or the place they had. Whoever calls this has to check
    /// afterwards that they still are a member, since [`Self::update_access`]
    /// only removes places that are there already.
    pub fn join(
        &self,
        host: &Host,
        location: VoiceChannelLocation,
        user_ref: &UserRef,
        participant_id: Option<CallParticipantId>,
        is_muted: bool,
    ) -> ApiResult<Reservation> {
        let reservation = self.lock().join(
            host,
            location,
            user_ref,
            participant_id,
            is_muted,
            Instant::now(),
        );
        self.changed.notify_one();
        reservation
    }

    /// Allows a request about a place, unless it is another user's or they sent
    /// too many.
    pub fn check(
        &self,
        voice_channel_id: VoiceChannelId,
        participant_id: CallParticipantId,
        user_ref: &UserRef,
    ) -> ApiResult<()> {
        let now = Instant::now();
        self.lock()
            .check(voice_channel_id, participant_id, user_ref, now)
    }

    pub fn set_muted(
        &self,
        voice_channel_id: VoiceChannelId,
        participant_id: CallParticipantId,
        user_ref: &UserRef,
        is_muted: bool,
    ) -> ApiResult<()> {
        let mut places = self.lock();
        let now = Instant::now();
        places.check(voice_channel_id, participant_id, user_ref, now)?;
        places.set_muted(voice_channel_id, participant_id, is_muted);
        drop(places);
        self.changed.notify_one();
        Ok(())
    }

    /// Gives up a user's place, if they have it.
    pub fn leave(&self, participant_id: CallParticipantId, user_ref: &UserRef) {
        self.remove(|_, place| {
            place.id == participant_id && place.user_ref == *user_ref
        });
    }

    fn remove(
        &self,
        is_removed: impl FnMut(&VoiceChannelLocation, &Place) -> bool,
    ) {
        for participant_id in self.lock().remove(is_removed) {
            self.sfu.remove(participant_id);
        }
        self.changed.notify_one();
    }

    /// Ends the places of users who lost access to their call, given each
    /// update about a local server once what it tells is stored.
    pub fn update_access(&self, update: &ClientWsUpdate) {
        match update {
            ClientWsUpdate::MembershipDeleted {
                server_ref,
                user_ref,
            } => self.remove(|location, place| {
                location.server_id == server_ref.id
                    && place.user_ref == *user_ref
            }),
            ClientWsUpdate::ServerDeleted { server_ref } => {
                self.end_all(server_ref.id);
            }
            ClientWsUpdate::ChannelDeleted { channel_id, .. } => {
                self.remove(|location, _| location.channel_id == *channel_id);
            }
            _ => {}
        }
    }

    /// Ends the calls in a server. Those who still are members can join again.
    pub fn end_all(&self, server_id: ServerId) {
        self.remove(|location, _| location.server_id == server_id);
    }

    /// The current call of a voice channel.
    pub fn get(
        &self,
        host: &Host,
        voice_channel_id: VoiceChannelId,
    ) -> ChannelCall {
        let mut places = self.lock();
        let revision = places.next_revision();
        places.channel_call(host, voice_channel_id, revision)
    }

    /// The current calls in the given servers, and the revision of that.
    pub fn get_by_servers(
        &self,
        host: &Host,
        server_ids: &[ServerId],
    ) -> (u64, Vec<ChannelCall>) {
        let mut places = self.lock();
        let revision = places.next_revision();
        let calls = places
            .calls
            .iter()
            .filter(|(_, call)| server_ids.contains(&call.location.server_id))
            .map(|(&id, _)| places.channel_call(host, id, revision))
            .filter(|call| call.call.is_some())
            .collect();
        (revision, calls)
    }
}

/// Keeps calls current and tells members of them until the host shuts down.
pub async fn run(state: AppState, sfu_events: SfuEvents) {
    // Apart, so that a slow database doesn't hold up what happens in calls
    tokio::join!(keep_current(&state.calls, sfu_events), send_changed(&state));
}

async fn keep_current(calls: &Calls, mut events: SfuEvents) {
    let mut expiry = tokio::time::interval(Duration::from_secs(1));
    loop {
        let gone = tokio::select! {
            Some(event) = events.recv() => {
                calls.lock().sfu_event(event, Instant::now())
            }
            _ = expiry.tick() => calls.lock().expire(Instant::now()),
        };
        for participant_id in gone {
            calls.sfu.remove(participant_id);
        }
        calls.changed.notify_one();
    }
}

/// Sends the calls that changed to the members of their servers.
async fn send_changed(state: &AppState) {
    let calls = &state.calls;
    let host = state.config.public_host();
    loop {
        calls.changed.notified().await;
        let changed = std::mem::take(&mut calls.lock().changed);
        if changed.is_empty() {
            continue;
        }
        for (voice_channel_id, server_id) in changed {
            let call = calls.get(host, voice_channel_id);
            if let Err(error) = send_call(state, server_id, call).await {
                log::warn!("Failed telling members of a call: {error}");
                calls.lock().changed.insert(voice_channel_id, server_id);
                calls.changed.notify_one();
            }
        }
        tokio::time::sleep(SEND_INTERVAL).await;
    }
}

async fn send_call(
    state: &AppState,
    server_id: ServerId,
    call: ChannelCall,
) -> ApiResult<()> {
    let owner = TextChannelOwner::Server(server_id);
    let members =
        queries::memberships::get_local_members_of(&*state.db_pool, owner)
            .await?;
    let (local, remote): (Vec<_>, Vec<_>) = members
        .into_iter()
        .partition(|user| state.config.locality(&user.host).is_local());
    let update = ClientWsUpdate::CallUpdated(call.clone());
    let _ = state
        .client_ws_manager
        .send_update_to_users(&local, update)
        .await;
    // Hosts that aren't connected are told that they missed it once they are
    let hosts: BTreeSet<_> = remote.into_iter().map(|user| user.host).collect();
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

/// Has clients get a peer's calls again. Updates of them may have been missed
/// before it connected, or when one of its connections closed.
pub fn peer_changed(state: &AppState, host: &Host) {
    let (state, host) = (state.clone(), host.clone());
    tokio::spawn(async move {
        while let Err(error) = tell_stale(&state, &host).await {
            log::warn!("Failed telling users of missed calls: {error}");
            tokio::time::sleep(Duration::from_secs(1)).await;
        }
    });
}

/// Tells the clients of users with servers on a peer to get its calls again.
async fn tell_stale(state: &AppState, host: &Host) -> ApiResult<()> {
    let peers = &state.federation_ws_manager;
    if !peers.host_supports(host, Capability::Calls).await {
        return Ok(());
    }
    let users = queries::memberships::get_local_users_with_memberships_on(
        &*state.db_pool,
        host,
    )
    .await?;
    let host = host.clone();
    let _ = state
        .client_ws_manager
        .send_update_to_users(&users, ClientWsUpdate::CallsStale { host })
        .await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use runelink_types::{call::CallStreamKind, server::ServerRef};
    use uuid::Uuid;

    use super::*;

    struct Test {
        places: Places,
        location: VoiceChannelLocation,
        now: Instant,
    }

    fn user(name: &str) -> UserRef {
        UserRef::new(name.into(), Host::parse("example.com").unwrap())
    }

    fn location() -> VoiceChannelLocation {
        VoiceChannelLocation {
            server_id: Uuid::new_v4().into(),
            channel_id: Uuid::new_v4().into(),
            voice_channel_id: Uuid::new_v4().into(),
        }
    }

    impl Test {
        fn new() -> Self {
            let mut test = Self {
                places: Places::default(),
                location: location(),
                now: Instant::now(),
            };
            test.event(SfuEvent::Replaced(Some(SfuId::new())));
            test
        }

        fn event(&mut self, event: SfuEvent) -> Vec<CallParticipantId> {
            self.places.sfu_event(event, self.now)
        }

        fn join(
            &mut self,
            name: &str,
            participant_id: Option<CallParticipantId>,
        ) -> ApiResult<CallParticipantId> {
            let user = user(name);
            self.join_as(&user, participant_id)
        }

        fn join_as(
            &mut self,
            user: &UserRef,
            participant_id: Option<CallParticipantId>,
        ) -> ApiResult<CallParticipantId> {
            let host = Host::parse("example.com").unwrap();
            let location = self.location;
            self.places
                .join(&host, location, user, participant_id, false, self.now)
                .map(|reservation| reservation.participant_id)
        }

        fn connect(&mut self, participant_id: CallParticipantId) {
            self.connected(participant_id, true);
        }

        fn connected(
            &mut self,
            participant_id: CallParticipantId,
            is_new: bool,
        ) {
            let streams = vec![CallStream {
                id: format!("{participant_id}:0"),
                kind: CallStreamKind::Audio,
            }];
            let unknown = self.event(SfuEvent::Media(MediaEvent::Connected {
                participant_id,
                streams,
                is_new,
            }));
            assert!(unknown.is_empty());
        }

        fn disconnect(&mut self, participant_id: CallParticipantId) {
            let event = MediaEvent::Disconnected(participant_id);
            self.event(SfuEvent::Media(event));
        }

        /// Returns whom the SFU has to remove.
        fn pass(&mut self, time: Duration) -> Vec<CallParticipantId> {
            self.now += time;
            self.places.expire(self.now)
        }

        /// Who members see in the call, and whether they were told of that.
        fn listed(&mut self) -> (Vec<CallParticipantId>, bool) {
            let id = self.location.voice_channel_id;
            let host = Host::parse("example.com").unwrap();
            let call = self.places.channel_call(&host, id, 1).call;
            let changed = self.places.changed.remove(&id).is_some();
            let ids = call.into_iter().flat_map(|call| call.participants);
            (ids.map(|participant| participant.id).collect(), changed)
        }
    }

    #[test]
    fn participants_are_listed_while_they_have_a_connection() {
        let mut test = Test::new();
        let alice = test.join("alice", None).unwrap();
        assert_eq!(test.listed(), (vec![], false));
        test.connect(alice);
        assert_eq!(test.listed(), (vec![alice], true));
        let bob = test.join("bob", None).unwrap();
        test.connect(bob);
        assert_eq!(test.listed(), (vec![alice, bob], true));

        // Connected places don't expire
        test.pass(RESERVED_FOR * 2);
        assert_eq!(test.listed(), (vec![alice, bob], false));

        test.disconnect(alice);
        assert_eq!(test.listed(), (vec![bob], true));
        test.disconnect(bob);
        assert_eq!(test.listed(), (vec![], true));
        assert!(test.places.calls.is_empty());
    }

    #[test]
    fn reserved_places_expire() {
        let mut test = Test::new();
        let alice = test.join("alice", None).unwrap();
        assert_eq!(test.pass(RESERVED_FOR), [alice]);
        assert!(test.places.calls.is_empty());
        // The SFU let them in at the last moment
        let unknown = test.event(SfuEvent::Media(MediaEvent::Connected {
            participant_id: alice,
            streams: vec![],
            is_new: true,
        }));
        assert_eq!(unknown, [alice]);
        assert_eq!(test.listed(), (vec![], false));
    }

    #[test]
    fn participants_keep_their_place_to_reconnect() {
        let mut test = Test::new();
        let alice = test.join("alice", None).unwrap();
        test.connect(alice);
        test.listed();

        // Even if their old connection changes and ends after they asked for a
        // new one
        assert_eq!(test.join("alice", Some(alice)).unwrap(), alice);
        test.connected(alice, false);
        test.listed();
        test.disconnect(alice);
        assert_eq!(test.listed(), (vec![alice], false));
        test.connect(alice);
        test.pass(RESERVED_FOR * 2);
        assert_eq!(test.listed().0, [alice]);

        // But not another user's
        assert_ne!(test.join("bob", Some(alice)).unwrap(), alice);
        // Nor if they don't come back
        test.join("alice", Some(alice)).unwrap();
        test.disconnect(alice);
        test.pass(RESERVED_FOR);
        assert_eq!(test.listed(), (vec![], true));
        assert_ne!(test.join("alice", Some(alice)).unwrap(), alice);
    }

    #[test]
    fn calls_move_to_the_next_sfu() {
        let mut test = Test::new();
        let alice = test.join("alice", None).unwrap();
        let bob = test.join("bob", None).unwrap();
        test.connect(alice);
        test.connect(bob);
        test.listed();

        test.event(SfuEvent::Replaced(None));
        assert!(test.join("carol", None).is_err());
        assert_eq!(test.listed(), (vec![alice, bob], false));
        test.pass(RESERVED_FOR / 2);
        test.event(SfuEvent::Replaced(Some(SfuId::new())));
        test.pass(RESERVED_FOR / 2);
        assert_eq!(test.listed(), (vec![alice, bob], true));
        test.connect(alice);
        test.pass(RESERVED_FOR);
        assert_eq!(test.listed(), (vec![alice], true));
    }

    #[test]
    fn places_and_requests_have_limits() {
        let mut test = Test::new();
        for _ in 0..MAX_PLACES_PER_USER {
            test.join("alice", None).unwrap();
        }
        assert!(test.join("alice", None).is_err());
        for n in MAX_PLACES_PER_USER..MAX_PLACES_PER_CALL {
            test.join(&format!("user{n}"), None).unwrap();
        }
        assert!(test.join("bob", None).is_err());
        test.location = location();
        test.join("bob", None).unwrap();

        let peer = Host::parse("peer.example.com").unwrap();
        let from_peer = |n: usize| UserRef::new(format!("u{n}"), peer.clone());
        for n in 0..MAX_PLACES_PER_PEER {
            if n % MAX_PLACES_PER_CALL == 0 {
                test.location = location();
            }
            test.join_as(&from_peer(n), None).unwrap();
        }
        test.location = location();
        assert!(test.join_as(&from_peer(1000), None).is_err());
        test.join("bob", None).unwrap();

        let (alice, bob) = (user("alice"), user("bob"));
        for _ in 0..MAX_REQUESTS {
            test.places.count_request(&alice, test.now).unwrap();
        }
        assert!(test.places.count_request(&alice, test.now).is_err());
        test.places.count_request(&bob, test.now).unwrap();
        test.pass(LIMIT_INTERVAL);
        test.places.count_request(&alice, test.now).unwrap();
    }

    #[test]
    fn losing_access_ends_places() {
        let calls = Calls::new(SfuLink::new().0);
        calls
            .lock()
            .sfu_event(SfuEvent::Replaced(Some(SfuId::new())), Instant::now());
        let host = Host::parse("example.com").unwrap();
        let (location, other) = (location(), location());
        let (alice, bob) = (user("alice"), user("bob"));
        let left = |update| {
            for location in [location, other] {
                for user in [&alice, &bob] {
                    calls.join(&host, location, user, None, false).unwrap();
                }
            }
            calls.update_access(&update);
            let calls = std::mem::take(&mut calls.lock().calls);
            [location, other].map(|location| {
                let call = calls.get(&location.voice_channel_id);
                let places = call.into_iter().flat_map(|call| &call.places);
                places
                    .map(|place| place.user_ref.name.to_string())
                    .collect::<Vec<_>>()
            })
        };
        let both = vec!["alice".to_string(), "bob".to_string()];
        let server_ref = ServerRef::new(host.clone(), location.server_id);
        assert_eq!(
            left(ClientWsUpdate::MembershipDeleted {
                server_ref: server_ref.clone(),
                user_ref: alice.clone(),
            }),
            [vec!["bob".to_string()], both.clone()]
        );
        assert_eq!(
            left(ClientWsUpdate::ChannelDeleted {
                server_ref: server_ref.clone(),
                channel_id: location.channel_id,
            }),
            [vec![], both.clone()]
        );
        let deleted = ClientWsUpdate::ServerDeleted { server_ref };
        assert_eq!(left(deleted), [vec![], both]);
    }
}
