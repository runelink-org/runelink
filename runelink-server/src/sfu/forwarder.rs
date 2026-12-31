//! Who receives what. str0m does WebRTC itself (ICE, DTLS, and SRTP) for each
//! media connection, and this passes packets between them.
//!
//! Nothing here does I/O: [`Forwarder`] is told what arrived and the time, and
//! leaves what should be sent in [`Forwarder::packets`] and
//! [`Forwarder::messages`].

use std::{
    collections::{HashMap, HashSet, VecDeque},
    net::SocketAddr,
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use runelink_types::call::{
    CallId, CallNegotiation, CallParticipantId, CallSecret, CallStream,
    CallStreamId, CallStreamKind, SfuId,
};
use str0m::{
    Candidate, Event, IceConnectionState, Input, Output, Rtc,
    change::SdpOffer,
    config::DtlsVersion,
    media::{Direction, Mid},
    net::{Protocol, Receive, TcpType, Transmit},
    rtp::{Extension, ExtensionValues, RtpPacket, RtpWrite},
};
use time::OffsetDateTime;
use uuid::Uuid;

use super::{
    audio::{Numbering, payload_for},
    protocol::{HostToSfu, JoinClaims, MediaEvent, SfuToHost},
};

/// How long a new media connection has to be established.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long an established one may be silent. Clients send something every few
/// seconds even while they are muted.
const SILENCE_TIMEOUT: Duration = Duration::from_secs(15);
/// How many media sections an offer may have. Each takes about 2 KB, and a
/// client needs one for each stream in the call.
const MAX_MEDIA_SECTIONS: usize = 64;
/// Browsers have about 25 lines in a section that [`Offer::read`] keeps, of up
/// to 200 bytes. str0m can take long to refuse an offer with many lines.
const MAX_SECTION_LINES: usize = 40;
const MAX_LINE_BYTES: usize = 1000;
/// How many streams a client may name, and how many addresses it may send from,
/// in the life of a media connection. str0m remembers each, and looks through
/// them for every packet. Browsers use a few.
const MAX_SSRCS: usize = 256;
const MAX_ADDRS: usize = 64;
/// What a client may send, above which packets are dropped, since audio is sent
/// to everyone else. Three times as many packets as 10 ms of audio in each
/// makes, and the highest bitrate of Opus with room for the rest.
const MAX_PACKETS_PER_SECOND: u32 = 300;
const MAX_BYTES_PER_SECOND: usize = 80_000;
/// The most audio in a packet, which leaves room for the headers that others
/// get. str0m panics if it doesn't fit into its buffer with them.
const MAX_AUDIO_BYTES: usize = 1200;

pub struct Forwarder {
    sfu_id: SfuId,
    /// Where clients send media, which str0m is given as each packet's
    /// destination
    public_addr: SocketAddr,
    host_key: Option<DecodingKey>,
    /// Join tokens that were used, until they expire
    used_tokens: HashMap<Uuid, i64>,
    connections: HashMap<CallParticipantId, Connection>,
    /// Which connection an address was last seen on, for the `addrs` of each
    by_addr: HashMap<SocketAddr, CallParticipantId>,
    next_connection: u64,
    received: VecDeque<(CallParticipantId, RtpPacket)>,
    /// Packets to send to clients
    pub packets: Vec<Transmit>,
    /// Messages to send to the host
    pub messages: Vec<SfuToHost>,
}

/// A participant's media connection
struct Connection {
    /// Differs when the participant connects again
    number: u64,
    call_id: CallId,
    rtc: Rtc,
    is_connected: bool,
    /// When it was created, and then when it last received anything
    last_active: Instant,
    /// When str0m wants to do something
    timeout: Instant,
    /// See [`Offer::ice`]. Another connection has others.
    ice: HashSet<String>,
    addrs: Vec<SocketAddr>,
    /// The streams that its offers named
    ssrcs: HashSet<u32>,
    /// What it sent since when, to limit it
    sent: Sent,
    /// The media sections that the participant sends in. They have one
    /// microphone, so only the first is used.
    sending: Vec<Mid>,
    /// The media section that they receive each stream in
    receiving: HashMap<CallStreamId, Mid>,
    /// Goes on when a section gets another stream, even if it had none
    /// meanwhile. The same number must never be encrypted twice.
    numbering: HashMap<Mid, Numbering>,
}

struct Sent {
    since: Instant,
    packets: u32,
    bytes: usize,
}

fn stream_id(participant_id: CallParticipantId, mid: Mid) -> CallStreamId {
    format!("{participant_id}:{mid}")
}

impl Forwarder {
    pub fn new(sfu_id: SfuId, public_addr: SocketAddr) -> Self {
        Self {
            sfu_id,
            public_addr,
            host_key: None,
            used_tokens: HashMap::new(),
            connections: HashMap::new(),
            by_addr: HashMap::new(),
            next_connection: 0,
            received: VecDeque::new(),
            packets: Vec::new(),
            messages: Vec::new(),
        }
    }

    /// When to call [`Self::time_passed`], if nothing happens before.
    pub fn timeout(&self) -> Option<Instant> {
        self.connections.values().map(|c| c.timeout).min()
    }

    pub fn host_message(&mut self, message: HostToSfu, now: Instant) {
        match message {
            HostToSfu::Welcome { public_key } => {
                self.host_key = URL_SAFE_NO_PAD
                    .decode(public_key)
                    .ok()
                    .map(|key| DecodingKey::from_ed_der(&key));
            }
            HostToSfu::Remove { participant_id } => {
                self.forget(participant_id);
            }
            HostToSfu::Negotiate {
                request,
                negotiation,
            } => {
                let participant_id = negotiation.participant_id;
                let result = self.negotiate(negotiation, now);
                self.messages
                    .push(SfuToHost::Negotiated { request, result });
                self.drain(participant_id, now);
            }
        }
    }

    /// The call that a join token lets its participant into.
    fn check_token(
        &mut self,
        participant_id: CallParticipantId,
        token: &str,
    ) -> Result<CallId, String> {
        let key = self.host_key.as_ref().ok_or("The SFU has no key yet")?;
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_audience(&[self.sfu_id]);
        validation.set_required_spec_claims(&["exp", "aud"]);
        validation.leeway = 0;
        let claims =
            jsonwebtoken::decode::<JoinClaims>(token, key, &validation)
                .map_err(|_| "The join token is invalid or expired")?
                .claims;
        if claims.participant_id != participant_id {
            return Err("The join token is for another participant".into());
        }
        if self.used_tokens.insert(claims.jti, claims.exp).is_some() {
            return Err("The join token was already used".into());
        }
        Ok(claims.call_id)
    }

    fn negotiate(
        &mut self,
        negotiation: CallNegotiation,
        now: Instant,
    ) -> Result<CallSecret, String> {
        let CallNegotiation {
            participant_id,
            join_token,
            offer,
            receive,
        } = negotiation;
        // Before the offer, so that nothing is parsed without a valid token
        let new_call = join_token
            .map(|token| self.check_token(participant_id, &token.0))
            .transpose()?;
        let Offer { sdp, ice, ssrcs } = Offer::read(&offer.0)?;
        if new_call.is_none()
            && self
                .connections
                .get(&participant_id)
                .is_none_or(|connection| !ice.is_subset(&connection.ice))
        {
            return Err("A new media connection needs a join token".into());
        }
        // The error would show clients addresses of this process's memory.
        // Finding it is slow, so another try needs a new token.
        let offer = SdpOffer::from_sdp_string(&sdp).map_err(|_| {
            self.disconnect(participant_id);
            "The offer is invalid"
        })?;
        let accept = |rtc: &mut Rtc| {
            rtc.sdp_api()
                .accept_offer(offer)
                .map(|answer| CallSecret(answer.to_sdp_string()))
                .map_err(|error| format!("The offer was refused: {error}"))
        };
        let answer = if let Some(call_id) = new_call {
            let mut rtc = self.new_rtc(now)?;
            let answer = accept(&mut rtc)?;
            self.forget(participant_id);
            self.next_connection += 1;
            self.connections.insert(
                participant_id,
                Connection {
                    number: self.next_connection,
                    call_id,
                    rtc,
                    is_connected: false,
                    last_active: now,
                    timeout: now,
                    ice,
                    addrs: Vec::new(),
                    ssrcs,
                    sent: Sent {
                        since: now,
                        packets: 0,
                        bytes: 0,
                    },
                    sending: Vec::new(),
                    receiving: HashMap::new(),
                    numbering: HashMap::new(),
                },
            );
            Ok(answer)
        } else {
            let connection = self.connection(participant_id);
            connection.ssrcs.extend(ssrcs);
            if connection.ssrcs.len() > MAX_SSRCS {
                Err("The offers have too many streams".into())
            } else {
                accept(&mut connection.rtc)
            }
        };
        // Some of a refused offer may have been applied
        let answer = answer.inspect_err(|_| self.disconnect(participant_id))?;
        let connection = self.connection(participant_id);
        connection.receiving = receive
            .into_iter()
            .map(|(mid, stream_id)| (stream_id, Mid::from(mid.as_str())))
            .filter(|(_, mid)| {
                connection.rtc.media(*mid).is_some_and(|media| {
                    media.direction().is_sending() && !media.disabled()
                })
            })
            .collect();
        Ok(answer)
    }

    /// The media connection of a participant who has one.
    fn connection(&mut self, id: CallParticipantId) -> &mut Connection {
        self.connections.get_mut(&id).expect("they have one")
    }

    fn new_rtc(&self, now: Instant) -> Result<Rtc, String> {
        let mut rtc = Rtc::builder()
            // Only answers clients, which know where to reach the SFU
            .set_ice_lite(true)
            // Whole packets, so that receivers see which were lost
            .set_rtp_mode(true)
            .clear_codecs()
            .enable_opus(true, true)
            // str0m would remember packets for feedback that isn't sent, so
            // this leaves out the extension with which it does
            .clear_extension_map()
            .set_extension(1, Extension::AudioLevel)
            .set_extension(4, Extension::RtpMid)
            // Newer ones hide what `has_only_handshakes` looks for
            .set_dtls_version(DtlsVersion::Dtls12)
            .build(now);
        let udp = Candidate::host(self.public_addr, "udp");
        let tcp = Candidate::builder()
            .tcp()
            .host(self.public_addr)
            .tcptype(TcpType::Passive)
            .build();
        for candidate in [udp, tcp] {
            let candidate = candidate.map_err(|error| error.to_string())?;
            rtc.add_local_candidate(candidate);
        }
        Ok(rtc)
    }

    fn forget(&mut self, participant_id: CallParticipantId) -> bool {
        let Some(connection) = self.connections.remove(&participant_id) else {
            return false;
        };
        for addr in connection.addrs {
            if self.by_addr.get(&addr) == Some(&participant_id) {
                self.by_addr.remove(&addr);
            }
        }
        true
    }

    /// Ends a media connection for a reason that the host doesn't know yet.
    fn disconnect(&mut self, participant_id: CallParticipantId) {
        if self.forget(participant_id) {
            self.messages
                .push(SfuToHost::Media(MediaEvent::Disconnected(
                    participant_id,
                )));
        }
    }

    /// Handles a packet from the internet. Returns whether it belongs to a
    /// participant's media connection.
    pub fn packet(
        &mut self,
        proto: Protocol,
        source: SocketAddr,
        packet: &[u8],
        now: Instant,
    ) -> bool {
        if is_dtls(packet) && !has_only_handshakes(packet) {
            return false;
        }
        let Ok(contents) = packet.try_into() else {
            return false;
        };
        let input = Input::Receive(
            now,
            Receive {
                proto,
                source,
                destination: self.public_addr,
                contents,
            },
        );
        // The first packets from an address have the ICE user name and a
        // checksum made with the password from the connection's answer.
        let known = self.by_addr.get(&source).copied().filter(|id| {
            self.connections
                .get(id)
                .is_some_and(|connection| connection.rtc.accepts(&input))
        });
        let found = known.or_else(|| {
            self.connections
                .iter()
                .find(|(_, connection)| connection.rtc.accepts(&input))
                .map(|(&id, _)| id)
        });
        let Some(id) = found else {
            return false;
        };
        let connection = self.connection(id);
        if connection.is_connected {
            connection.last_active = now;
        }
        if known.is_none() {
            if connection.addrs.len() == MAX_ADDRS {
                self.disconnect(id);
                return false;
            }
            connection.addrs.push(source);
            self.by_addr.insert(source, id);
        }
        let connection = self.connection(id);
        // str0m makes room for a stream before it authenticates the packet
        let is_unknown =
            rtp_ssrc(packet).is_some_and(|s| !connection.ssrcs.contains(&s));
        if is_unknown || !connection.sent.allows(packet.len(), now) {
            return true;
        }
        // An error doesn't end the connection, since anyone could send packets
        // with the client's address
        let _ = connection.rtc.handle_input(input);
        self.drain(id, now);
        self.forward_received(now);
        true
    }

    /// Does what is due. Has to be called at least every second or so.
    pub fn time_passed(&mut self, now: Instant) {
        let mut due = Vec::new();
        let mut ended = Vec::new();
        for (&id, connection) in &mut self.connections {
            let limit = if connection.is_connected {
                SILENCE_TIMEOUT
            } else {
                CONNECT_TIMEOUT
            };
            if now.saturating_duration_since(connection.last_active) > limit {
                ended.push(id);
            } else if connection.timeout <= now {
                let _ = connection.rtc.handle_input(Input::Timeout(now));
                due.push(id);
            }
        }
        for id in ended {
            self.disconnect(id);
        }
        for id in due {
            self.drain(id, now);
        }
        self.forward_received(now);
        let unix_time = OffsetDateTime::now_utc().unix_timestamp();
        self.used_tokens
            .retain(|_, expires_at| *expires_at >= unix_time);
    }

    /// Takes what a connection has to send and say, until it only waits for
    /// time to pass. This has to follow every change to it.
    fn drain(&mut self, id: CallParticipantId, now: Instant) {
        let Some(connection) = self.connections.get_mut(&id) else {
            return;
        };
        let microphone = connection.sending.first().copied();
        let mut has_connected = false;
        let mut has_time = false;
        loop {
            let event = match connection.rtc.poll_output() {
                // It sends new audio only once it is told the time again
                Ok(Output::Timeout(timeout)) if timeout <= now && !has_time => {
                    has_time = true;
                    let _ = connection.rtc.handle_input(Input::Timeout(now));
                    continue;
                }
                Ok(Output::Timeout(timeout)) => {
                    connection.timeout = timeout;
                    break;
                }
                Ok(Output::Transmit(packet)) => {
                    self.packets.push(packet);
                    continue;
                }
                Ok(Output::Event(event)) => event,
                Err(error) => {
                    // Clients could fill the log with it
                    log::debug!("The media connection of {id} failed: {error}");
                    return self.disconnect(id);
                }
            };
            match event {
                Event::Connected => {
                    connection.is_connected = true;
                    connection.last_active = now;
                    has_connected = true;
                }
                Event::IceConnectionStateChange(
                    IceConnectionState::Disconnected,
                )
                | Event::Closed => return self.disconnect(id),
                Event::MediaAdded(media) => {
                    connection.set_direction(media.mid, media.direction);
                }
                Event::MediaChanged(media) => {
                    connection.set_direction(media.mid, media.direction);
                }
                Event::RtpPacket(packet) => {
                    self.received.push_back((id, packet));
                }
                _ => {}
            }
        }
        let new_microphone = connection.sending.first().copied();
        if has_connected
            || connection.is_connected && new_microphone != microphone
        {
            let streams = new_microphone
                .map(|mid| CallStream {
                    id: stream_id(id, mid),
                    kind: CallStreamKind::Audio,
                })
                .into_iter()
                .collect();
            self.messages.push(SfuToHost::Media(MediaEvent::Connected {
                participant_id: id,
                streams,
                is_new: has_connected,
            }));
        }
    }

    fn forward_received(&mut self, now: Instant) {
        while let Some((from, packet)) = self.received.pop_front() {
            self.forward(from, &packet, now);
        }
    }

    /// Sends a packet to everyone who asked for its stream.
    fn forward(
        &mut self,
        from: CallParticipantId,
        packet: &RtpPacket,
        now: Instant,
    ) {
        let Some(sender) = self.connections.get_mut(&from) else {
            return;
        };
        let Some(is_red) = sender.accept_audio(packet) else {
            return;
        };
        let Some(&microphone) = sender.sending.first() else {
            return;
        };
        let stream_id = stream_id(from, microphone);
        let call_id = sender.call_id;
        let source = (sender.number, *packet.header.ssrc);
        let mut receivers = Vec::new();
        for (&id, receiver) in &mut self.connections {
            if receiver.call_id == call_id
                && receiver.is_connected
                && receiver
                    .send_audio(&stream_id, source, packet, is_red, now)
                    .is_some()
            {
                receivers.push(id);
            }
        }
        for id in receivers {
            self.drain(id, now);
        }
    }
}

fn is_dtls(packet: &[u8]) -> bool {
    matches!(packet.first(), Some(20..64))
}

/// Whether all records in a DTLS 1.2 packet are handshakes or alerts. Others
/// are messages of data channels, which str0m reads even though no offer may
/// have any, and a few can keep it busy for long.
fn has_only_handshakes(mut packet: &[u8]) -> bool {
    while let Some(kind) = packet.first() {
        let Some(&[high, low]) = packet.get(11..13) else {
            return false;
        };
        if !(20..=22).contains(kind) {
            return false;
        }
        let end = 13 + usize::from(u16::from_be_bytes([high, low]));
        packet = packet.get(end..).unwrap_or_default();
    }
    true
}

/// The SSRC of an RTP packet, or none for one of another protocol, which share
/// the port (RFC 7983 and 5761).
fn rtp_ssrc(packet: &[u8]) -> Option<u32> {
    let is_rtp = packet.first()? >> 6 == 2
        && !(64..96).contains(&(packet.get(1)? & 0x7f));
    let ssrc = packet.get(8..12)?.try_into().ok()?;
    is_rtp.then(|| u32::from_be_bytes(ssrc))
}

/// An offer with only what audio needs. str0m can take minutes to read a small
/// offer that was made for that, and nothing else happens meanwhile.
struct Offer {
    sdp: String,
    /// The lines with the client's ICE user names and passwords
    ice: HashSet<String>,
    ssrcs: HashSet<u32>,
}

/// The attributes that are kept. Among others, that leaves out simulcast, which
/// is for video, and candidates, since the SFU answers whatever address a
/// client connects from.
const OFFER_ATTRIBUTES: [&str; 20] = [
    "bundle-only",
    "extmap",
    "extmap-allow-mixed",
    "fingerprint",
    "fmtp",
    "group",
    "ice-options",
    "ice-pwd",
    "ice-ufrag",
    "inactive",
    "mid",
    "recvonly",
    "rtcp-fb",
    "rtcp-mux",
    "rtcp-rsize",
    "rtpmap",
    "sendonly",
    "sendrecv",
    "setup",
    "ssrc",
];

/// Whether a header extension is one that [`Forwarder::new_rtc`] has. str0m
/// would look for the end of a malformed one in all the lines that follow.
fn is_used_extension(value: &str) -> bool {
    value.split_once(' ').is_some_and(|(id, uri)| {
        id.parse::<u8>().is_ok()
            && [Extension::AudioLevel, Extension::RtpMid]
                .iter()
                .any(|extension| extension.as_uri() == uri)
    })
}

impl Offer {
    fn read(offer: &str) -> Result<Self, String> {
        let mut lines = Vec::new();
        let mut sections = 0;
        let mut lines_in_section = 0;
        let mut ice = HashSet::new();
        let mut ssrcs = HashSet::new();
        for line in offer.lines() {
            if let Some(media) = line.strip_prefix("m=") {
                if !media.starts_with("audio ") {
                    return Err("Calls only have audio".into());
                }
                sections += 1;
                lines_in_section = 0;
            } else if let Some(attribute) = line.strip_prefix("a=") {
                let (name, value) =
                    attribute.split_once(':').unwrap_or((attribute, ""));
                if !OFFER_ATTRIBUTES.contains(&name)
                    || name == "extmap" && !is_used_extension(value)
                    // How video is sent again
                    || name == "fmtp"
                        && value.to_ascii_lowercase().contains("apt=")
                {
                    continue;
                }
                match name {
                    "ice-ufrag" | "ice-pwd" => {
                        ice.insert(line.to_string());
                    }
                    "ssrc" => {
                        let ssrc = value.split(' ').next().unwrap_or_default();
                        let ssrc = ssrc
                            .parse::<u32>()
                            .map_err(|_| "The offer has an invalid stream")?;
                        ssrcs.insert(ssrc);
                    }
                    _ => {}
                }
            }
            lines_in_section += 1;
            if sections > MAX_MEDIA_SECTIONS
                || lines_in_section > MAX_SECTION_LINES
                || line.len() > MAX_LINE_BYTES
                || ssrcs.len() > MAX_SSRCS
            {
                return Err("The offer has too much in it".into());
            }
            lines.push(line);
        }
        Ok(Self {
            sdp: lines.join("\r\n") + "\r\n",
            ice,
            ssrcs,
        })
    }
}

impl Sent {
    /// Counts a packet, and says whether it is within the limits.
    fn allows(&mut self, bytes: usize, now: Instant) -> bool {
        if now.saturating_duration_since(self.since) >= Duration::from_secs(1) {
            (self.since, self.packets, self.bytes) = (now, 0, 0);
        }
        self.packets += 1;
        self.bytes += bytes;
        self.packets <= MAX_PACKETS_PER_SECOND
            && self.bytes <= MAX_BYTES_PER_SECOND
    }
}

impl Connection {
    /// Notes whether the participant sends in a media section.
    fn set_direction(&mut self, mid: Mid, direction: Direction) {
        if !direction.is_receiving() {
            self.sending.retain(|other| *other != mid);
        } else if !self.sending.contains(&mid) {
            self.sending.push(mid);
        }
    }

    /// Whether to forward a packet that the participant sent, and if so,
    /// whether it is redundant audio.
    fn accept_audio(&mut self, packet: &RtpPacket) -> Option<bool> {
        let microphone = *self.sending.first()?;
        let mid = self
            .rtc
            .direct_api()
            .stream_rx(&packet.header.ssrc)
            .map(|stream| stream.mid());
        // Packets without audio only measure the network
        if mid != Some(microphone)
            || !(1..=MAX_AUDIO_BYTES).contains(&packet.payload.len())
        {
            return None;
        }
        let payload_type = packet.header.payload_type;
        // Opus is the only codec
        let params = self.rtc.codec_config().params().first()?;
        let is_red = params.red() == Some(payload_type);
        (is_red || params.pt() == payload_type).then_some(is_red)
    }

    /// Sends a packet of a stream to the participant, if they asked for it.
    /// Returns none if not.
    fn send_audio(
        &mut self,
        stream_id: &str,
        source: (u64, u32),
        packet: &RtpPacket,
        is_red: bool,
        now: Instant,
    ) -> Option<()> {
        let mid = *self.receiving.get(stream_id)?;
        let params = self.rtc.codec_config().params().first()?;
        let (opus, red) = (params.pt(), params.red());
        let payload =
            payload_for(&packet.payload, is_red, red.is_some(), *opus)?;
        let mut api = self.rtc.direct_api();
        let stream = api.stream_tx_by_mid(mid, None)?;
        let (number, time) = self.numbering.entry(mid).or_default().next(
            source,
            *packet.seq_no as i64,
            packet.time.numer() as i64,
            now,
        )?;
        let header = &packet.header;
        stream.write_rtp(
            RtpWrite::new(
                red.filter(|_| is_red).unwrap_or(opus),
                number.into(),
                time,
                packet.timestamp,
                payload.as_ref(),
            )
            .marker(header.marker)
            // Lets clients show who is speaking
            .ext_vals(ExtensionValues {
                audio_level: header.ext_vals.audio_level,
                voice_activity: header.ext_vals.voice_activity,
                ..Default::default()
            }),
        );
        Some(())
    }
}

#[cfg(test)]
mod tests;
