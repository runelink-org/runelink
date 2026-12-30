//! Prototype of the SFU process: it forwards media between the participants
//! of calls, and answers to its host over the internal API.
//!
//! One task owns every media connection. str0m does WebRTC itself (ICE, DTLS,
//! SRTP, retransmission, and bandwidth estimation) without any I/O, so this
//! moves packets between it and the sockets, and decides which layer of each
//! video to forward to whom.

use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    error::Error,
    net::SocketAddr,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use futures_util::{SinkExt, StreamExt};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use runelink_types::call::{
    CallId, CallJoinClaims, CallParticipantId, CallStream, CallStreamId,
    CallStreamKind, HostToSfu, SfuToHost,
};
use str0m::{
    Candidate, Event, IceConnectionState, Input, Output, Rtc,
    bwe::{Bitrate, BweKind},
    change::SdpOffer,
    format::CodecExtra,
    media::{
        Direction, Frequency, KeyframeRequestKind, MediaData, MediaKind,
        MediaTime, Mid, Rid,
    },
    net::{Protocol, Receive, TcpType},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::mpsc::{
        Receiver, Sender, UnboundedSender, channel, unbounded_channel,
    },
};
use tokio_tungstenite::tungstenite::{Message, client::IntoClientRequest};
use uuid::Uuid;

/// The simulcast encodings clients name, from the lowest
const RIDS: [&str; 3] = ["q", "h", "f"];
/// A spatial layer, which is an index in [`RIDS`], and a temporal layer
type Layer = (usize, u8);

/// Runs until the host closes stdin or its connection.
pub async fn run() -> Result<(), Box<dyn Error>> {
    str0m::crypto::from_feature_flags().install_process_default();
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();
    let mut line = async || {
        let line = stdin.next_line().await?;
        line.ok_or_else(|| Box::<dyn Error>::from("expected a line on stdin"))
    };
    let mut request = line().await?.into_client_request()?;
    let authorization = format!("Bearer {}", line().await?).parse()?;
    request.headers_mut().insert("authorization", authorization);
    let media_addr: SocketAddr = line().await?.parse()?;

    let udp = UdpSocket::bind(media_addr).await?;
    let listener = TcpListener::bind(media_addr).await?;
    let (socket, _) = tokio_tungstenite::connect_async(request).await?;
    let (mut sink, mut stream) = socket.split();
    let (to_host, mut outgoing) = unbounded_channel::<SfuToHost>();
    tokio::spawn(async move {
        while let Some(message) = outgoing.recv().await {
            let json = serde_json::to_string(&message).expect("valid JSON");
            if sink.send(Message::text(json)).await.is_err() {
                break;
            }
        }
    });
    let mut sfu = Sfu {
        id: Uuid::new_v4(),
        addr: udp.local_addr()?,
        udp,
        tcp: HashMap::new(),
        connections: HashMap::new(),
        by_addr: HashMap::new(),
        queue: VecDeque::new(),
        to_host,
        host_key: None,
        used_tokens: HashSet::new(),
        next_connection: 0,
    };
    sfu.tell_host(SfuToHost::Hello { sfu_id: sfu.id });

    let (tcp_sender, mut tcp_packets) = channel::<TcpPacket>(1024);
    let mut packet = vec![0; 2000];
    let mut allocate = tokio::time::interval(Duration::from_millis(500));
    loop {
        let timeout = sfu
            .connections
            .values()
            .map(|connection| connection.timeout)
            .min()
            .unwrap_or_else(|| Instant::now() + Duration::from_secs(1));
        tokio::select! {
            message = stream.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    sfu.host_message(serde_json::from_str(&text)?);
                }
                Some(Ok(_)) => {}
                _ => return Ok(()),
            },
            // Closed when the host stops, even if it was killed
            Err(_) | Ok(None) = stdin.next_line() => return Ok(()),
            result = sfu.udp.recv_from(&mut packet) => {
                // Errors are about packets sent before, on some systems
                if let Ok((length, from)) = result {
                    sfu.packet(Protocol::Udp, from, &packet[..length]);
                }
            }
            Some((from, packet)) = tcp_packets.recv() => match packet {
                Some(packet) => sfu.packet(Protocol::Tcp, from, &packet),
                None => { sfu.tcp.remove(&from); }
            },
            Ok((stream, from)) = listener.accept() => {
                let (sender, receiver) = channel(1024);
                sfu.tcp.insert(from, sender);
                let packets = tcp_sender.clone();
                tokio::spawn(tcp_connection(stream, from, receiver, packets));
            }
            _ = allocate.tick() => sfu.tick(),
            _ = tokio::time::sleep_until(timeout.into()) => sfu.time_passed(),
        }
        sfu.propagate();
    }
}

type TcpPacket = (SocketAddr, Option<Vec<u8>>);

/// Media over TCP has the length of each packet before it (RFC 4571).
async fn tcp_connection(
    stream: TcpStream,
    from: SocketAddr,
    mut outgoing: Receiver<Vec<u8>>,
    packets: Sender<TcpPacket>,
) {
    let _ = stream.set_nodelay(true);
    let (mut reader, mut writer) = stream.into_split();
    tokio::spawn(async move {
        while let Some(packet) = outgoing.recv().await {
            let mut framed = (packet.len() as u16).to_be_bytes().to_vec();
            framed.extend(packet);
            if writer.write_all(&framed).await.is_err() {
                break;
            }
        }
    });
    while let Ok(length) = reader.read_u16().await {
        let mut packet = vec![0; length.into()];
        if reader.read_exact(&mut packet).await.is_err() {
            break;
        }
        if packets.send((from, Some(packet))).await.is_err() {
            return;
        }
    }
    let _ = packets.send((from, None)).await;
}

/// The bitrate of a temporal layer, without the layers it builds on
#[derive(Default)]
struct Rate {
    bytes: u64,
    bps: u64,
}

/// A stream that a participant sends
struct Track {
    mid: Mid,
    kind: MediaKind,
    rates: [[Rate; 3]; 3],
    keyframe_asked: [Option<Instant>; 3],
}

/// A stream that a participant receives
struct Subscription {
    mid: Mid,
    from: CallParticipantId,
    from_mid: Mid,
    /// What the bandwidth allows
    target: Layer,
    /// What is forwarded, once a keyframe allowed switching to it
    current: Option<Layer>,
    /// The connection and layer that RTP times are lined up with
    source: Option<(u64, usize)>,
    offset: i64,
    last: Option<(i64, Instant)>,
}

struct Connection {
    /// Differs when a participant connects again
    number: u64,
    call_id: CallId,
    rtc: Rtc,
    connected: bool,
    timeout: Instant,
    tracks: Vec<Track>,
    subscriptions: Vec<Subscription>,
    estimate: Option<u64>,
}

enum Queued {
    Media(CallParticipantId, Box<MediaData>),
    Keyframe(CallParticipantId, Mid),
}

struct Sfu {
    id: Uuid,
    addr: SocketAddr,
    udp: UdpSocket,
    tcp: HashMap<SocketAddr, Sender<Vec<u8>>>,
    connections: HashMap<CallParticipantId, Connection>,
    by_addr: HashMap<SocketAddr, CallParticipantId>,
    queue: VecDeque<Queued>,
    to_host: UnboundedSender<SfuToHost>,
    host_key: Option<DecodingKey>,
    used_tokens: HashSet<Uuid>,
    next_connection: u64,
}

impl Sfu {
    fn tell_host(&self, message: SfuToHost) {
        let _ = self.to_host.send(message);
    }

    fn host_message(&mut self, message: HostToSfu) {
        match message {
            HostToSfu::Welcome { public_key } => {
                let key = URL_SAFE_NO_PAD.decode(public_key);
                self.host_key =
                    key.ok().map(|key| DecodingKey::from_ed_der(&key));
            }
            HostToSfu::Remove { participant_id } => self.remove(participant_id),
            HostToSfu::Negotiate {
                request,
                participant_id,
                join_token,
                offer,
                receive,
            } => {
                let result = self
                    .negotiate(participant_id, join_token, &offer, receive)
                    .map_err(|error| error.to_string());
                self.tell_host(SfuToHost::Negotiated { request, result });
                self.drain(participant_id);
            }
        }
    }

    /// The call a token lets its participant into.
    fn check_token(
        &mut self,
        participant_id: CallParticipantId,
        token: &str,
    ) -> Result<CallId, Box<dyn Error>> {
        let key = self.host_key.as_ref().ok_or("no key from the host yet")?;
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_audience(&[self.id]);
        validation.leeway = 0;
        let claims =
            jsonwebtoken::decode::<CallJoinClaims>(token, key, &validation)?
                .claims;
        if claims.participant_id != participant_id {
            return Err("the join token is for another participant".into());
        }
        // Forgetting those that expired is left out of the prototype
        if !self.used_tokens.insert(claims.jti) {
            return Err("the join token was already used".into());
        }
        Ok(claims.call_id)
    }

    fn negotiate(
        &mut self,
        participant_id: CallParticipantId,
        join_token: Option<String>,
        offer: &str,
        receive: BTreeMap<String, CallStreamId>,
    ) -> Result<String, Box<dyn Error>> {
        let offer = SdpOffer::from_sdp_string(offer)?;
        if let Some(token) = join_token {
            let call_id = self.check_token(participant_id, &token)?;
            self.next_connection += 1;
            let mut rtc = Rtc::builder()
                .set_ice_lite(true)
                .clear_codecs()
                .enable_opus(true, false)
                .enable_vp8(true)
                .enable_bwe(Some(Bitrate::kbps(600)))
                .build(Instant::now());
            rtc.add_local_candidate(Candidate::host(self.addr, "udp")?);
            rtc.add_local_candidate(
                Candidate::builder()
                    .tcp()
                    .host(self.addr)
                    .tcptype(TcpType::Passive)
                    .build()?,
            );
            // Replaces the connection of a participant who reconnects
            self.connections.insert(
                participant_id,
                Connection {
                    number: self.next_connection,
                    call_id,
                    rtc,
                    connected: false,
                    timeout: Instant::now(),
                    tracks: Vec::new(),
                    subscriptions: Vec::new(),
                    estimate: None,
                },
            );
        }
        let connection = self
            .connections
            .get(&participant_id)
            .ok_or("a new connection needs a join token")?;
        let call_id = connection.call_id;
        // Only streams of the participant's own call
        let wanted: Vec<_> = receive
            .into_iter()
            .filter_map(|(mid, stream)| {
                let (from, from_mid) = stream.split_once(':')?;
                let from = from.parse().ok()?;
                let from_mid = Mid::from(from_mid);
                self.connections
                    .get(&from)
                    .filter(|other| other.call_id == call_id)
                    .map(|_| (Mid::from(mid.as_str()), from, from_mid))
            })
            .collect();
        let connection = self.connections.get_mut(&participant_id).unwrap();
        let answer = connection.rtc.sdp_api().accept_offer(offer)?;
        connection
            .subscriptions
            .retain(|old| wanted.contains(&(old.mid, old.from, old.from_mid)));
        for (mid, from, from_mid) in wanted {
            if connection.subscriptions.iter().any(|old| old.mid == mid) {
                continue;
            }
            connection.subscriptions.push(Subscription {
                mid,
                from,
                from_mid,
                target: (0, 2),
                current: None,
                source: None,
                offset: 0,
                last: None,
            });
        }
        Ok(answer.to_sdp_string())
    }

    fn remove(&mut self, participant_id: CallParticipantId) {
        self.connections.remove(&participant_id);
        self.by_addr.retain(|_, id| *id != participant_id);
        self.tell_host(SfuToHost::Disconnected { participant_id });
    }

    fn tell_streams(&self, participant_id: CallParticipantId) {
        let Some(connection) = self.connections.get(&participant_id) else {
            return;
        };
        if !connection.connected {
            return;
        }
        let streams = connection
            .tracks
            .iter()
            .map(|track| CallStream {
                id: format!("{participant_id}:{}", track.mid),
                kind: match track.kind {
                    MediaKind::Audio => CallStreamKind::Audio,
                    MediaKind::Video => CallStreamKind::Video,
                },
            })
            .collect();
        self.tell_host(SfuToHost::Connected {
            participant_id,
            streams,
        });
    }

    fn packet(&mut self, proto: Protocol, source: SocketAddr, packet: &[u8]) {
        let Ok(contents) = packet.try_into() else {
            return;
        };
        let input = Input::Receive(
            Instant::now(),
            Receive {
                proto,
                source,
                destination: self.addr,
                contents,
            },
        );
        // Packets are matched to connections by where they come from, or by
        // the ICE user name in the first ones from an address.
        let known = self.by_addr.get(&source).copied().filter(|id| {
            let connection = self.connections.get(id);
            connection.is_some_and(|c| c.rtc.accepts(&input))
        });
        let Some(id) = known.or_else(|| {
            let mut connections = self.connections.iter();
            connections
                .find(|(_, connection)| connection.rtc.accepts(&input))
                .map(|(&id, _)| id)
        }) else {
            return;
        };
        if known.is_none() {
            self.by_addr.insert(source, id);
        }
        if let Some(connection) = self.connections.get_mut(&id) {
            let _ = connection.rtc.handle_input(input);
        }
        self.drain(id);
    }

    fn time_passed(&mut self) {
        let now = Instant::now();
        let mut due = Vec::new();
        for (&id, connection) in &mut self.connections {
            if connection.timeout <= now {
                let _ = connection.rtc.handle_input(Input::Timeout(now));
                due.push(id);
            }
        }
        for id in due {
            self.drain(id);
        }
    }

    /// Sends what a connection has to send, until it only waits for time.
    /// This has to follow every change to it.
    fn drain(&mut self, id: CallParticipantId) {
        let Some(connection) = self.connections.get_mut(&id) else {
            return;
        };
        let mut streams_changed = false;
        loop {
            let event = match connection.rtc.poll_output() {
                Ok(Output::Timeout(timeout)) => {
                    connection.timeout = timeout;
                    break;
                }
                Ok(Output::Transmit(packet)) => {
                    if packet.proto == Protocol::Udp {
                        let _ = self
                            .udp
                            .try_send_to(&packet.contents, packet.destination);
                    } else if let Some(tcp) = self.tcp.get(&packet.destination)
                    {
                        let _ = tcp.try_send(packet.contents.to_vec());
                    }
                    continue;
                }
                Ok(Output::Event(event)) => event,
                Err(error) => {
                    eprintln!("Connection of {id} failed: {error}");
                    return self.remove(id);
                }
            };
            match event {
                Event::Connected => {
                    connection.connected = true;
                    streams_changed = true;
                }
                Event::IceConnectionStateChange(
                    IceConnectionState::Disconnected,
                ) => return self.remove(id),
                Event::MediaAdded(media)
                    if media.direction == Direction::RecvOnly =>
                {
                    connection.tracks.push(Track {
                        mid: media.mid,
                        kind: media.kind,
                        rates: Default::default(),
                        keyframe_asked: [None; 3],
                    });
                    streams_changed = true;
                }
                Event::MediaChanged(media)
                    if media.direction == Direction::Inactive =>
                {
                    connection.tracks.retain(|track| track.mid != media.mid);
                    streams_changed = true;
                }
                Event::MediaData(data) => {
                    self.queue.push_back(Queued::Media(id, Box::new(data)));
                }
                Event::KeyframeRequest(request) => {
                    self.queue.push_back(Queued::Keyframe(id, request.mid));
                }
                Event::EgressBitrateEstimate(BweKind::Twcc {
                    estimate,
                    ..
                }) => connection.estimate = Some(estimate.as_u64()),
                _ => {}
            }
        }
        if streams_changed {
            self.tell_streams(id);
        }
    }

    fn propagate(&mut self) {
        while let Some(queued) = self.queue.pop_front() {
            match queued {
                Queued::Media(from, data) => self.forward(from, &data),
                Queued::Keyframe(id, mid) => {
                    let subscription =
                        self.connections.get(&id).and_then(|connection| {
                            let mut all = connection.subscriptions.iter();
                            all.find(|subscription| subscription.mid == mid)
                        });
                    if let Some(subscription) = subscription {
                        let (layer, _) =
                            subscription.current.unwrap_or(subscription.target);
                        let (from, mid) =
                            (subscription.from, subscription.from_mid);
                        self.ask_keyframe(from, mid, layer);
                    }
                }
            }
        }
    }

    fn ask_keyframe(
        &mut self,
        from: CallParticipantId,
        mid: Mid,
        layer: usize,
    ) {
        let Some(connection) = self.connections.get_mut(&from) else {
            return;
        };
        let mut tracks = connection.tracks.iter_mut();
        let Some(track) = tracks.find(|track| track.mid == mid) else {
            return;
        };
        let asked = &mut track.keyframe_asked[layer];
        if asked.is_some_and(|at| at.elapsed() < Duration::from_millis(300)) {
            return;
        }
        *asked = Some(Instant::now());
        if let Some(mut writer) = connection.rtc.writer(mid) {
            // Streams without simulcast have no RID
            let kind = KeyframeRequestKind::Pli;
            let rid = Rid::from(RIDS[layer]);
            if writer.request_keyframe(Some(rid), kind).is_err() {
                let _ = writer.request_keyframe(None, kind);
            }
        }
        self.drain(from);
    }

    /// Forwards a frame to everyone who should get its layer.
    fn forward(&mut self, from: CallParticipantId, data: &MediaData) {
        let layer = data
            .rid
            .and_then(|rid| RIDS.iter().position(|name| *name == &*rid))
            .unwrap_or(0);
        let keyframe = data.is_keyframe();
        // Whether later frames of this temporal layer can be decoded from here
        let (temporal, sync) = match &data.codec_extra {
            CodecExtra::Vp8(vp8) => {
                (vp8.layer_index.min(2), vp8.sync || keyframe)
            }
            _ => (0, true),
        };
        let Some(connection) = self.connections.get_mut(&from) else {
            return;
        };
        let source = (connection.number, layer);
        let mut tracks = connection.tracks.iter_mut();
        let Some(track) = tracks.find(|track| track.mid == data.mid) else {
            return;
        };
        let is_video = track.kind.is_video();
        track.rates[layer][usize::from(temporal)].bytes +=
            data.data.len() as u64;
        if is_video && !data.contiguous && !keyframe {
            self.ask_keyframe(from, data.mid, layer);
        }
        let ids: Vec<_> = self.connections.keys().copied().collect();
        let mut keyframes_needed = Vec::new();
        for id in ids {
            let connection = self.connections.get_mut(&id).unwrap();
            if !connection.connected {
                continue;
            }
            let Some(subscription) = connection
                .subscriptions
                .iter_mut()
                .find(|s| s.from == from && s.from_mid == data.mid)
            else {
                continue;
            };
            let same_source = subscription
                .source
                .is_some_and(|(number, _)| number == source.0);
            if is_video {
                if !same_source {
                    subscription.current = None;
                }
                let target = subscription.target;
                if subscription.current.map(|(layer, _)| layer)
                    != Some(target.0)
                    && layer == target.0
                {
                    if keyframe {
                        subscription.current = Some(target);
                    } else {
                        keyframes_needed.push(layer);
                    }
                }
                let Some(current) = &mut subscription.current else {
                    continue;
                };
                if current.0 != layer {
                    continue;
                }
                if current.0 == target.0
                    && (target.1 < current.1 || sync && temporal == target.1)
                {
                    current.1 = target.1;
                }
                if temporal > current.1 {
                    continue;
                }
            }
            let frequency = if is_video {
                Frequency::NINETY_KHZ
            } else {
                Frequency::FORTY_EIGHT_KHZ
            };
            let time = data.time.rebase(frequency).numer() as i64;
            if subscription.source != Some(source) {
                // Layers and connections have unrelated RTP times, so a new
                // one is lined up by when it arrived.
                if let Some((last, at)) = subscription.last {
                    let passed =
                        data.network_time.saturating_duration_since(at);
                    let passed = passed.as_micros() as i64
                        * i64::from(frequency.get())
                        / 1_000_000;
                    subscription.offset = last + passed.max(1) - time;
                }
                subscription.source = Some(source);
            }
            let time = time + subscription.offset;
            subscription.last = Some((time, data.network_time));
            if let Some(writer) = connection.rtc.writer(subscription.mid)
                && let Some(pt) = writer.match_params(data.params)
            {
                let _ = writer.write(
                    pt,
                    data.network_time,
                    MediaTime::new(time as u64, frequency),
                    data.data.clone(),
                );
            }
            self.drain(id);
        }
        for layer in keyframes_needed {
            self.ask_keyframe(from, data.mid, layer);
        }
    }

    fn tick(&mut self) {
        for connection in self.connections.values_mut() {
            for track in &mut connection.tracks {
                for rate in track.rates.iter_mut().flatten() {
                    // Smoothed over about a second and a half
                    let bytes = std::mem::take(&mut rate.bytes);
                    rate.bps = (rate.bps * 2 + bytes * 16) / 3;
                }
            }
        }
        let ids: Vec<_> = self.connections.keys().copied().collect();
        for id in ids {
            self.allocate(id);
            self.drain(id);
        }
    }

    /// Picks a layer for each video a participant receives. Each gets the
    /// lowest, and then all go up a step at a time while the estimated
    /// bandwidth allows.
    fn allocate(&mut self, id: CallParticipantId) {
        const AUDIO_BPS: u64 = 40_000;
        let Some(connection) = self.connections.get(&id) else {
            return;
        };
        let mut audio = 0;
        // The layers of each video, with what each costs in all
        let mut ladders: Vec<(usize, Vec<(Layer, u64)>)> = Vec::new();
        for (index, wanted) in connection.subscriptions.iter().enumerate() {
            let Some(track) =
                self.connections.get(&wanted.from).and_then(|c| {
                    c.tracks.iter().find(|track| track.mid == wanted.from_mid)
                })
            else {
                continue;
            };
            if track.kind.is_audio() {
                audio += AUDIO_BPS;
                continue;
            }
            let mut steps = Vec::new();
            for (spatial, rates) in track.rates.iter().enumerate() {
                let mut total = 0;
                for (temporal, rate) in rates.iter().enumerate() {
                    total += rate.bps;
                    if rate.bps > 1000 {
                        steps.push(((spatial, temporal as u8), total));
                    }
                }
            }
            if !steps.is_empty() {
                ladders.push((index, steps));
            }
        }
        let connection = self.connections.get_mut(&id).unwrap();
        let budget = connection.estimate.map_or(u64::MAX, |estimate| {
            (estimate * 95 / 100).saturating_sub(audio)
        });
        let mut chosen = vec![0; ladders.len()];
        let mut used: u64 = ladders.iter().map(|(_, steps)| steps[0].1).sum();
        let mut next_step = None;
        loop {
            let mut moved = false;
            for (chosen, (index, steps)) in chosen.iter_mut().zip(&ladders) {
                let Some(&(layer, bps)) = steps.get(*chosen + 1) else {
                    continue;
                };
                let more = bps.saturating_sub(steps[*chosen].1);
                // Going above what is sent now needs room to spare, so that
                // it doesn't go up and down
                let current = connection.subscriptions[*index].current;
                let is_up = current.is_none_or(|current| layer > current);
                let spare = if is_up { more / 5 } else { 0 };
                if used + more + spare <= budget {
                    *chosen += 1;
                    used += more;
                    moved = true;
                } else {
                    next_step.get_or_insert(used + more + spare);
                }
            }
            if !moved {
                break;
            }
        }
        for (chosen, (index, steps)) in chosen.iter().zip(&ladders) {
            connection.subscriptions[*index].target = steps[*chosen].0;
        }
        let top: u64 = ladders
            .iter()
            .filter_map(|(_, steps)| steps.last())
            .map(|(_, bps)| bps)
            .sum();
        connection.rtc.bwe().set_bitrate(
            Bitrate::bps(next_step.map_or(0, |step| step + audio)),
            Bitrate::bps((top + audio) * 12 / 10),
        );
    }
}
