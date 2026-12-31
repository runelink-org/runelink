//! Drives a forwarder with str0m as the clients, on a clock and a network of
//! its own.

use std::{
    collections::BTreeMap,
    net::{IpAddr, Ipv4Addr},
};

use ed25519_dalek::{SigningKey, pkcs8::EncodePrivateKey};
use jsonwebtoken::{EncodingKey, Header};
use str0m::{change::SdpPendingOffer, media::MediaKind};

use super::*;

const SFU_ADDR: SocketAddr =
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 0, 2, 1)), 7100);

/// A host's calls, with the clients in them
struct Test {
    forwarder: Forwarder,
    key: EncodingKey,
    call_id: CallId,
    now: Instant,
    clients: Vec<Client>,
}

struct Client {
    id: CallParticipantId,
    rtc: Rtc,
    addr: SocketAddr,
    /// Where its packets come from, which a router could change
    source: SocketAddr,
    /// The media section it sends in, and the last one it receives in
    microphone: Mid,
    receiver: Option<Mid>,
    /// Whether its packets get through
    online: bool,
    heard: Vec<(u64, Vec<u8>)>,
}

fn key(seed: u8) -> (EncodingKey, String) {
    let key = SigningKey::from_bytes(&[seed; 32]);
    let public_key = URL_SAFE_NO_PAD.encode(key.verifying_key().to_bytes());
    let private_key = key.to_pkcs8_der().unwrap();
    (EncodingKey::from_ed_der(private_key.as_bytes()), public_key)
}

impl Test {
    fn new() -> Self {
        str0m::crypto::from_feature_flags().install_process_default();
        let (key, public_key) = key(1);
        let mut forwarder = Forwarder::new(SfuId::new(), SFU_ADDR);
        let now = Instant::now();
        forwarder.host_message(HostToSfu::Welcome { public_key }, now);
        Self {
            forwarder,
            key,
            call_id: CallId::new(),
            now,
            clients: Vec::new(),
        }
    }

    fn claims(&self, participant_id: CallParticipantId) -> JoinClaims {
        let iat = OffsetDateTime::now_utc().unix_timestamp();
        JoinClaims {
            iss: "example.com".into(),
            aud: self.forwarder.sfu_id,
            sub: "alice@example.com".into(),
            call_id: self.call_id,
            participant_id,
            jti: Uuid::new_v4(),
            iat,
            exp: iat + 30,
        }
    }

    fn token(&self, claims: &JoinClaims) -> String {
        let header = Header::new(Algorithm::EdDSA);
        jsonwebtoken::encode(&header, claims, &self.key).unwrap()
    }

    fn negotiate(
        &mut self,
        participant_id: CallParticipantId,
        join_token: Option<String>,
        offer: String,
        receive: BTreeMap<String, CallStreamId>,
    ) -> Result<String, String> {
        let message = HostToSfu::Negotiate {
            request: 7,
            negotiation: CallNegotiation {
                participant_id,
                join_token: join_token.map(CallSecret),
                offer: CallSecret(offer),
                receive,
            },
        };
        self.forwarder.host_message(message, self.now);
        let messages = &mut self.forwarder.messages;
        let index = messages
            .iter()
            .position(|m| matches!(m, SfuToHost::Negotiated { .. }))
            .unwrap();
        match messages.remove(index) {
            SfuToHost::Negotiated { request: 7, result } => {
                result.map(|answer| answer.0)
            }
            _ => unreachable!(),
        }
    }

    /// Adds a client that sends audio and gets the audio of the clients
    /// `from`.
    fn join(&mut self, supports_red: bool, from: &[usize]) -> usize {
        let index = self.clients.len();
        let host = 10 + u8::try_from(index).unwrap();
        let addr = SocketAddr::new(Ipv4Addr::new(192, 0, 2, host).into(), 5000);
        let client = Client {
            id: CallParticipantId::new(),
            rtc: Rtc::builder()
                .set_rtp_mode(true)
                .clear_codecs()
                .enable_opus(true, supports_red)
                .build(self.now),
            addr,
            source: addr,
            microphone: Mid::new(),
            receiver: None,
            online: true,
            heard: Vec::new(),
        };
        self.clients.push(client);
        self.connect(index, from);
        index
    }

    /// Negotiates a client's first offer.
    fn connect(&mut self, index: usize, from: &[usize]) {
        let from: Vec<_> = from
            .iter()
            .map(|&from| {
                let client = &self.clients[from];
                stream_id(client.id, client.microphone)
            })
            .collect();
        let (offer, pending, receive) = self.clients[index].offer(&from);
        let id = self.clients[index].id;
        let token = self.token(&self.claims(id));
        let answer = self.negotiate(id, Some(token), offer, receive).unwrap();
        self.clients[index].accept(pending, &answer);
    }

    /// Has a client that is connected receive a stream in its last section, or
    /// none.
    fn receive(&mut self, index: usize, stream: Option<CallStreamId>) {
        let client = &mut self.clients[index];
        let mid = client.receiver.unwrap();
        let direction = match &stream {
            Some(_) => Direction::RecvOnly,
            None => Direction::Inactive,
        };
        let mut api = client.rtc.sdp_api();
        api.set_direction(mid, direction);
        let (offer, pending) = api.apply().unwrap();
        let receive = stream.map(|stream| (mid.to_string(), stream));
        let (id, offer) = (client.id, offer.to_sdp_string());
        let receive = receive.into_iter().collect();
        let answer = self.negotiate(id, None, offer, receive).unwrap();
        self.clients[index].accept(pending, &answer);
        self.deliver();
    }

    /// Lets time pass until `done`, or for a minute.
    fn run_until(&mut self, mut done: impl FnMut(&mut Self) -> bool) {
        let end = self.now + Duration::from_secs(60);
        while !done(self) {
            assert!(self.now < end, "it didn't happen in time");
            self.now += Duration::from_millis(10);
            self.forwarder.time_passed(self.now);
            for client in &mut self.clients {
                client.rtc.handle_input(Input::Timeout(self.now)).unwrap();
            }
            self.deliver();
        }
    }

    fn deliver(&mut self) {
        loop {
            let mut sent = false;
            for client in &mut self.clients {
                for packet in client.drain() {
                    if client.online {
                        sent = true;
                        self.forwarder.packet(
                            packet.proto,
                            client.source,
                            &packet.contents,
                            self.now,
                        );
                    }
                }
            }
            for packet in std::mem::take(&mut self.forwarder.packets) {
                sent = true;
                let mut clients = self.clients.iter_mut();
                if let Some(client) =
                    clients.find(|c| c.source == packet.destination && c.online)
                {
                    let receive = Receive {
                        proto: packet.proto,
                        source: SFU_ADDR,
                        destination: client.addr,
                        contents: (&*packet.contents).try_into().unwrap(),
                    };
                    let input = Input::Receive(self.now, receive);
                    client.rtc.handle_input(input).unwrap();
                }
            }
            if !sent {
                break;
            }
        }
    }

    /// The streams of those whose connection came up since the last call.
    fn connected(&mut self) -> Vec<(CallParticipantId, usize)> {
        std::mem::take(&mut self.forwarder.messages)
            .into_iter()
            .filter_map(|message| match message {
                SfuToHost::Media(MediaEvent::Connected {
                    participant_id,
                    streams,
                    ..
                }) => Some((participant_id, streams.len())),
                _ => None,
            })
            .collect()
    }

    fn run_until_connected(&mut self, count: usize) {
        let mut connected = Vec::new();
        self.run_until(|test| {
            connected.extend(test.connected());
            connected.len() >= count
        });
        assert!(connected.iter().all(|(_, streams)| *streams == 1));
    }

    fn say(&mut self, index: usize, number: u64, payload: &[u8], red: bool) {
        let client = &mut self.clients[index];
        let params = client.rtc.codec_config().params()[0];
        let pt = if red {
            params.red().unwrap()
        } else {
            params.pt()
        };
        let mut api = client.rtc.direct_api();
        let stream = api.stream_tx_by_mid(client.microphone, None).unwrap();
        stream.write_rtp(RtpWrite::new(
            pt,
            number.into(),
            number as u32 * 960,
            self.now,
            payload,
        ));
        client.rtc.handle_input(Input::Timeout(self.now)).unwrap();
        self.deliver();
    }
}

impl Client {
    fn offer(
        &mut self,
        from: &[CallStreamId],
    ) -> (String, SdpPendingOffer, BTreeMap<String, CallStreamId>) {
        let candidate = Candidate::host(self.addr, "udp").unwrap();
        self.rtc.add_local_candidate(candidate);
        let mut api = self.rtc.sdp_api();
        let audio = MediaKind::Audio;
        self.microphone =
            api.add_media(audio, Direction::SendOnly, None, None, None);
        let receive = from
            .iter()
            .map(|stream_id| {
                let direction = Direction::RecvOnly;
                let mid = api.add_media(audio, direction, None, None, None);
                self.receiver = Some(mid);
                (mid.to_string(), stream_id.clone())
            })
            .collect();
        let (offer, pending) = api.apply().unwrap();
        (offer.to_sdp_string(), pending, receive)
    }

    fn accept(&mut self, pending: SdpPendingOffer, answer: &str) {
        let answer = str0m::change::SdpAnswer::from_sdp_string(answer).unwrap();
        self.rtc.sdp_api().accept_answer(pending, answer).unwrap();
    }

    fn drain(&mut self) -> Vec<Transmit> {
        let mut packets = Vec::new();
        loop {
            match self.rtc.poll_output().unwrap() {
                Output::Timeout(_) => return packets,
                Output::Transmit(packet) => packets.push(packet),
                Output::Event(Event::RtpPacket(packet)) => {
                    if !packet.payload.is_empty() {
                        self.heard
                            .push((*packet.seq_no, packet.payload.to_vec()));
                    }
                }
                Output::Event(_) => {}
            }
        }
    }
}

#[test]
fn participants_hear_whom_they_asked_for() {
    let mut test = Test::new();
    let alice = test.join(true, &[]);
    let bob = test.join(true, &[alice]);
    // Doesn't support redundant audio, which others can still send it
    let carol = test.join(false, &[alice, bob]);
    test.call_id = CallId::new();
    let mallory = test.join(true, &[alice]);
    test.run_until_connected(4);

    let block = 0x80 | 111;
    let red = [block, 15, 0, 2, 111, 1, 2, 3, 4];
    test.say(alice, 100, &red, true);
    test.say(alice, 102, &[5, 6], false);
    test.say(bob, 1, &[7], false);

    let heard = test.clients[bob].heard.clone();
    assert_eq!(heard, [(1, red.to_vec()), (3, vec![5, 6])]);
    let heard = test.clients[carol].heard.clone();
    let expected = [(1, vec![3, 4]), (3, vec![5, 6]), (1, vec![7])];
    assert_eq!(heard, expected);
    assert_eq!(test.clients[alice].heard, []);
    // Is in another call
    assert_eq!(test.clients[mallory].heard, []);
}

#[test]
fn floods_are_not_forwarded() {
    let mut test = Test::new();
    let alice = test.join(true, &[]);
    let bob = test.join(true, &[alice]);
    test.run_until_connected(2);
    for number in 0..500 {
        test.say(alice, number, &[1], false);
    }
    // It sends a few others too
    let missing =
        MAX_PACKETS_PER_SECOND as usize - test.clients[bob].heard.len();
    assert!(missing < 20, "{missing}");
}

#[test]
fn connections_that_stopped_or_never_came_up_end() {
    let mut test = Test::new();
    let alice = test.join(true, &[]);
    let bob = test.join(true, &[alice]);
    test.run_until_connected(2);
    test.clients[bob].online = false;
    let carol = CallParticipantId::new();
    let (offer, ..) = test.clients[alice].offer(&[]);
    let token = test.token(&test.claims(carol));
    test.negotiate(carol, Some(token), offer, BTreeMap::new())
        .unwrap();

    let mut ended = Vec::new();
    test.run_until(|test| {
        for message in test.forwarder.messages.drain(..) {
            if let SfuToHost::Media(MediaEvent::Disconnected(id)) = message {
                ended.push(id);
            }
        }
        ended.len() == 2
    });
    assert!(ended.contains(&test.clients[bob].id));
    assert!(ended.contains(&carol));
    assert_eq!(test.forwarder.connections.len(), 1);
}

#[test]
fn removed_participants_need_a_new_token() {
    let mut test = Test::new();
    let alice = test.join(true, &[]);
    let bob = test.join(true, &[alice]);
    test.run_until_connected(2);

    let participant_id = test.clients[alice].id;
    let remove = HostToSfu::Remove { participant_id };
    test.forwarder.host_message(remove, test.now);
    // The host knows already
    assert!(test.forwarder.messages.is_empty());
    test.say(alice, 1, &[1], false);
    assert_eq!(test.clients[bob].heard, []);

    let (offer, ..) = test.clients[alice].offer(&[]);
    let result = test.negotiate(participant_id, None, offer, BTreeMap::new());
    assert_eq!(
        result.unwrap_err(),
        "A new media connection needs a join token"
    );
}

#[test]
fn join_tokens_work_once_and_only_as_issued() {
    let mut test = Test::new();
    let id = CallParticipantId::new();
    let mut client = Test::new();
    client.join(true, &[]);
    let (offer, ..) = client.clients[0].offer(&[]);
    let try_token = |test: &mut Test, token| {
        let receive = BTreeMap::new();
        test.negotiate(id, Some(token), offer.clone(), receive)
            .map(|_| ())
    };

    let expired = JoinClaims {
        exp: OffsetDateTime::now_utc().unix_timestamp() - 1,
        ..test.claims(id)
    };
    let other_sfu = JoinClaims {
        aud: SfuId::new(),
        ..test.claims(id)
    };
    let other_participant = test.claims(CallParticipantId::new());
    for claims in [expired, other_sfu, other_participant] {
        let token = test.token(&claims);
        try_token(&mut test, token).unwrap_err();
    }
    let header = Header::new(Algorithm::EdDSA);
    let forged =
        jsonwebtoken::encode(&header, &test.claims(id), &key(2).0).unwrap();
    try_token(&mut test, forged).unwrap_err();
    assert!(test.forwarder.connections.is_empty());

    let token = test.token(&test.claims(id));
    try_token(&mut test, token.clone()).unwrap();
    // Even once unused ones were forgotten
    test.forwarder.time_passed(test.now);
    let error = try_token(&mut test, token).unwrap_err();
    assert_eq!(error, "The join token was already used");
}

#[test]
fn offers_have_limits() {
    let read = |lines: &str| Offer::read(lines).map(|offer| offer.sdp);
    let section = "m=audio 9 UDP/TLS/RTP/SAVPF 111\r\n";
    assert!(read(&section.repeat(MAX_MEDIA_SECTIONS)).is_ok());
    assert!(read(&section.repeat(MAX_MEDIA_SECTIONS + 1)).is_err());
    assert!(read("m=video 9 UDP/TLS/RTP/SAVPF 96\r\n").is_err());
    assert!(read("m=application 9 UDP/DTLS/SCTP x\r\n").is_err());
    let codec = "a=rtpmap:1 opus/48000\r\n";
    assert!(read(&codec.repeat(MAX_SECTION_LINES)).is_ok());
    assert!(read(&codec.repeat(MAX_SECTION_LINES + 1)).is_err());
    assert!(read(&format!("a=mid:{}", "1".repeat(MAX_LINE_BYTES))).is_err());
    let streams = |count| {
        let ssrcs = 0..count;
        let sections = ssrcs.map(|n| format!("m=audio 9\r\na=ssrc:{n} x\r\n"));
        Offer::read(&sections.collect::<String>())
            .map(|offer| offer.ssrcs.len())
    };
    assert_eq!(streams(3), Ok(3));
    let unneeded = "a=candidate:1 1 udp 1 192.0.2.1 9 typ host\r\n\
                    a=simulcast:recv a;b\r\na=rid:a recv\r\n\
                    a=fmtp:97 apt=96\r\na=fmtp:97 APT=1;APT=1\r\n";
    assert_eq!(read(&format!("{section}{unneeded}")).unwrap(), section);
    let level = "a=extmap:1 urn:ietf:params:rtp-hdrext:ssrc-audio-level\r\n";
    let extensions = format!("{section}{level}a=extmap:2\r\na=extmap:3 x\r\n");
    assert_eq!(read(&extensions).unwrap(), format!("{section}{level}"));
}

#[test]
fn invalid_offers_end_the_connection() {
    let mut test = Test::new();
    let alice = test.join(true, &[]);
    test.run_until_connected(1);
    let id = test.clients[alice].id;
    let ice = test.forwarder.connections[&id].ice.iter();
    let offer = ice.map(|line| format!("{line}\r\n")).collect::<String>();
    let error = test.negotiate(id, None, offer, BTreeMap::new());
    assert_eq!(error.unwrap_err(), "The offer is invalid");
    assert!(test.forwarder.connections.is_empty());
    let messages = &test.forwarder.messages;
    assert!(messages.iter().any(|message| matches!(
        message,
        SfuToHost::Media(MediaEvent::Disconnected(ended)) if *ended == id
    )));
}

#[test]
fn streams_that_no_offer_named_are_ignored() {
    let mut test = Test::new();
    let alice = test.join(true, &[]);
    let bob = test.join(true, &[alice]);
    test.run_until_connected(2);
    test.say(alice, 1, &[1], false);
    let source = test.clients[alice].source;
    for ssrc in 0..1000_u32 {
        let mut packet = vec![0x80, 111, 0, 1, 0, 0, 0, 1];
        packet.extend(ssrc.to_be_bytes());
        packet.extend([7; 40]);
        test.forwarder
            .packet(Protocol::Udp, source, &packet, test.now);
        let id = test.clients[alice].id;
        let rtc = &mut test.forwarder.connection(id).rtc;
        assert!(rtc.direct_api().stream_rx(&ssrc.into()).is_none());
    }
    test.say(alice, 2, &[2], false);
    assert_eq!(test.clients[bob].heard.len(), 2);
}

#[test]
fn data_channels_are_ignored() {
    let mut test = Test::new();
    let alice = test.join(true, &[]);
    test.run_until_connected(1);
    let client = &mut test.clients[alice];
    client.rtc.direct_api().start_sctp(true);
    client.rtc.handle_input(Input::Timeout(test.now)).unwrap();
    let packets = client.drain();
    assert!(packets.iter().any(|packet| is_dtls(&packet.contents)));
    let source = client.source;
    for packet in packets {
        let is_used = test.forwarder.packet(
            Protocol::Udp,
            source,
            &packet.contents,
            test.now,
        );
        assert_eq!(is_used, !is_dtls(&packet.contents));
    }
    let answers = &test.forwarder.packets;
    assert!(!answers.iter().any(|packet| is_dtls(&packet.contents)));
}

#[test]
fn numbers_go_on_in_a_section_that_was_unused() {
    let mut test = Test::new();
    let alice = test.join(true, &[]);
    let bob = test.join(true, &[alice]);
    test.run_until_connected(2);
    test.say(alice, 100, &[1], false);
    test.say(alice, 101, &[2], false);

    for (number, from) in [(102, None), (103, Some(alice))] {
        let stream = from.map(|from| {
            let from = &test.clients[from];
            stream_id(from.id, from.microphone)
        });
        test.receive(bob, stream);
        test.say(alice, number, &[3], false);
    }
    let heard = test.clients[bob].heard.clone();
    assert_eq!(heard, [(1, vec![1]), (2, vec![2]), (4, vec![3])]);
}

#[test]
fn audio_that_is_too_large_is_not_forwarded() {
    let mut test = Test::new();
    let alice = test.join(true, &[]);
    let bob = test.join(true, &[alice]);
    test.run_until_connected(2);
    test.say(alice, 1, &[1; MAX_AUDIO_BYTES + 1], false);
    test.say(alice, 2, &[1; MAX_AUDIO_BYTES], false);
    assert_eq!(test.clients[bob].heard.len(), 1);
}

#[test]
fn connections_from_too_many_addresses_end() {
    let mut test = Test::new();
    let alice = test.join(true, &[]);
    test.run_until_connected(1);
    let id = test.clients[alice].id;
    for port in 6000.. {
        if !test.forwarder.connections.contains_key(&id) {
            assert_eq!(usize::from(port - 6000), MAX_ADDRS);
            break;
        }
        assert!(test.forwarder.by_addr.len() <= MAX_ADDRS);
        test.clients[alice].source.set_port(port);
        // Its ICE checks keep coming, now from another address
        let known = test.forwarder.connections[&id].addrs.len();
        test.run_until(|test| {
            let connection = test.forwarder.connections.get(&id);
            connection.is_none_or(|c| c.addrs.len() > known)
        });
    }
    assert!(test.forwarder.by_addr.is_empty());
}
