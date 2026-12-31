//! Voice calls, with str0m as the clients' WebRTC.

use std::{
    collections::BTreeMap,
    net::{SocketAddr, UdpSocket as StdUdpSocket},
    time::{Duration, Instant},
};

use runelink_client::ws::{Error, HostErrorKind, Status};
use runelink_types::{
    CallNegotiation, CallParticipant, CallParticipantId, CallReply,
    CallRequest, CallSecret, CallStreamId, ChannelCall, ClientWsReply,
    ClientWsRequest, ClientWsUpdate, Host, HostCalls, ServerChannelKind, SfuId,
    VoiceChannelRef,
};
use str0m::{
    Candidate, Event, Input, Output, Rtc,
    change::SdpAnswer,
    format::Codec,
    media::{Direction, MediaKind, Mid},
    net::{Protocol, Receive},
    rtp::RtpWrite,
};
use tokio::{
    net::UdpSocket,
    sync::mpsc::{self, UnboundedReceiver, UnboundedSender},
    task::JoinHandle,
    time,
};

use crate::{
    TIMEOUT,
    host::TestHost,
    user::{PASSWORD, TestUser},
};

/// A participant's media connection
struct Caller {
    participant_id: CallParticipantId,
    sfu_id: SfuId,
    /// The audio they send
    stream: CallStreamId,
    say: UnboundedSender<Vec<u8>>,
    heard: UnboundedReceiver<Vec<u8>>,
    task: JoinHandle<()>,
}

impl Drop for Caller {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Caller {
    /// Joins a voice channel's call to send audio and get the audio of
    /// `streams`, with the place `participant_id` if there is one.
    async fn join(
        user: &TestUser,
        channel: &VoiceChannelRef,
        participant_id: Option<CallParticipantId>,
        streams: &[CallStreamId],
    ) -> Result<Self, Error> {
        let join = CallRequest::Join {
            participant_id,
            is_muted: false,
        };
        let CallReply::Joined {
            participant_id,
            join_token,
            sfu_id,
            ..
        } = user.call(channel, join).await?
        else {
            panic!("unexpected reply to joining");
        };

        str0m::crypto::from_feature_flags().install_process_default();
        let socket = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let mut rtc = Rtc::builder()
            .set_rtp_mode(true)
            .clear_codecs()
            .enable_opus(true, false)
            .build(Instant::now());
        rtc.add_local_candidate(Candidate::host(addr, "udp").unwrap());
        let mut offer = rtc.sdp_api();
        let audio = MediaKind::Audio;
        let mut add =
            |direction| offer.add_media(audio, direction, None, None, None);
        let microphone = add(Direction::SendOnly);
        let receive: BTreeMap<_, _> = streams
            .iter()
            .map(|id| (add(Direction::RecvOnly).to_string(), id.clone()))
            .collect();
        let (offer, pending) = offer.apply().unwrap();
        let negotiation = CallNegotiation {
            participant_id,
            join_token: Some(join_token),
            offer: CallSecret(offer.to_sdp_string()),
            receive,
        };
        let negotiate = CallRequest::Negotiate(negotiation);
        let CallReply::Negotiated { answer } =
            user.call(channel, negotiate).await?
        else {
            panic!("unexpected reply to an offer");
        };
        let answer = SdpAnswer::from_sdp_string(&answer.0).unwrap();
        rtc.sdp_api().accept_answer(pending, answer).unwrap();

        let (say, to_say) = mpsc::unbounded_channel();
        let (hear, heard) = mpsc::unbounded_channel();
        Ok(Self {
            participant_id,
            sfu_id,
            stream: format!("{participant_id}:{microphone}"),
            say,
            heard,
            task: tokio::spawn(run(
                rtc, socket, addr, microphone, to_say, hear,
            )),
        })
    }

    /// Whether audio from `speaker` arrives within a time.
    async fn hears(&mut self, speaker: &Caller, limit: Duration) -> bool {
        let audio = uuid::Uuid::new_v4().as_bytes().to_vec();
        time::timeout(limit, async {
            loop {
                speaker.say.send(audio.clone()).unwrap();
                let next =
                    time::timeout(Duration::from_millis(20), self.heard.recv());
                if next.await.is_ok_and(|heard| heard.unwrap() == audio) {
                    return;
                }
            }
        })
        .await
        .is_ok()
    }
}

async fn run(
    mut rtc: Rtc,
    socket: UdpSocket,
    addr: SocketAddr,
    microphone: Mid,
    mut to_say: UnboundedReceiver<Vec<u8>>,
    hear: UnboundedSender<Vec<u8>>,
) {
    let mut buffer = vec![0; 2000];
    let mut number = 0;
    loop {
        let timeout = loop {
            match rtc.poll_output().unwrap() {
                Output::Timeout(timeout) => break timeout,
                Output::Transmit(packet) => {
                    // Fails while there is no SFU
                    let to = packet.destination;
                    let _ = socket.send_to(&packet.contents, to).await;
                }
                Output::Event(Event::RtpPacket(packet)) => {
                    let _ = hear.send(packet.payload.to_vec());
                }
                Output::Event(_) => {}
            }
        };
        tokio::select! {
            Ok((length, source)) = socket.recv_from(&mut buffer) => {
                let receive = Receive {
                    proto: Protocol::Udp,
                    source,
                    destination: addr,
                    contents: buffer[..length].try_into().unwrap(),
                };
                let input = Input::Receive(Instant::now(), receive);
                rtc.handle_input(input).unwrap();
            }
            () = time::sleep_until(timeout.into()) => {
                rtc.handle_input(Input::Timeout(Instant::now())).unwrap();
            }
            Some(audio) = to_say.recv() => {
                number += 1;
                let mut codecs = rtc.codec_config().params().iter();
                let opus = codecs.find(|p| p.spec().codec == Codec::Opus);
                let pt = opus.unwrap().pt();
                let mut api = rtc.direct_api();
                if let Some(stream) = api.stream_tx_by_mid(microphone, None) {
                    let time = number as u32 * 960;
                    let now = Instant::now();
                    stream.write_rtp(
                        RtpWrite::new(pt, number.into(), time, now, audio),
                    );
                }
            }
        }
    }
}

impl TestUser {
    async fn call(
        &self,
        voice_channel_ref: &VoiceChannelRef,
        call_request: CallRequest,
    ) -> Result<CallReply, Error> {
        let voice_channel_ref = voice_channel_ref.clone();
        let reply = self
            .request(ClientWsRequest::Calls {
                voice_channel_ref,
                call_request,
            })
            .await?;
        let ClientWsReply::Calls(reply) = reply else {
            panic!("unexpected reply: {reply:?}");
        };
        Ok(reply)
    }

    async fn calls(&self, host: &Host) -> HostCalls {
        request!(
            self,
            ClientWsRequest::CallsGetAll {
                target_host: Some(host.clone()),
            },
            ClientWsReply::CallsGetAll(calls) => calls
        )
    }

    /// Waits until the call that updates show is as expected.
    async fn sees(
        &mut self,
        expected: impl Fn(&[CallParticipant]) -> bool,
    ) -> ChannelCall {
        self.next_update(|update| match update {
            ClientWsUpdate::CallUpdated(call) => {
                let participants = call.call.as_ref().map(|c| &*c.participants);
                expected(participants.unwrap_or_default()).then_some(call)
            }
            _ => None,
        })
        .await
    }

    /// Waits until exactly these participants are in the call.
    async fn sees_in_call(&mut self, callers: &[&Caller]) {
        self.sees(|participants| {
            let ids = participants.iter().map(|participant| participant.id);
            ids.eq(callers.iter().map(|caller| caller.participant_id))
        })
        .await;
    }
}

/// Two hosts with a user each, who are in a server with a voice channel on the
/// first host
async fn start() -> (TestHost, TestHost, TestUser, TestUser, VoiceChannelRef) {
    let host = TestHost::start_with_calls().await;
    let peer = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let bob = TestUser::sign_up(&peer, "bob").await;
    let kind = ServerChannelKind::Voice;
    let channel = alice.create_channel_of(kind).await.unwrap();
    bob.join(channel.server_ref()).await;
    let channel = channel.voice_channel_ref().unwrap();
    let join = CallRequest::Join {
        participant_id: None,
        is_muted: false,
    };
    // The SFU takes a moment to start. This place is never used, so it expires.
    time::timeout(TIMEOUT, async {
        while alice.call(&channel, join.clone()).await.is_err() {
            time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the SFU didn't start in time");
    (host, peer, alice, bob, channel)
}

/// Lets both hear each other, and waits until both see both in the call.
async fn connect(
    alice: &mut TestUser,
    bob: &mut TestUser,
    channel: &VoiceChannelRef,
) -> (Caller, Caller) {
    let mut a = Caller::join(alice, channel, None, &[]).await.unwrap();
    alice.sees_in_call(&[&a]).await;
    let streams = [a.stream.clone()];
    let mut b = Caller::join(bob, channel, None, &streams).await.unwrap();
    alice.sees_in_call(&[&a, &b]).await;
    bob.sees_in_call(&[&a, &b]).await;
    assert!(b.hears(&a, TIMEOUT).await);
    // Alice reconnects, since these clients offer only once
    let (id, streams) = (Some(a.participant_id), [b.stream.clone()]);
    a = Caller::join(alice, channel, id, &streams).await.unwrap();
    assert!(a.hears(&b, TIMEOUT).await);
    (a, b)
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn members_on_other_hosts_talk_in_a_call() {
    let (host, mut peer, mut alice, mut bob, channel) = start().await;
    let (mut a, b) = connect(&mut alice, &mut bob, &channel).await;

    let set_muted = CallRequest::SetMuted {
        participant_id: b.participant_id,
        is_muted: true,
    };
    // Nobody else can mute bob
    let error = alice.call(&channel, set_muted.clone()).await.unwrap_err();
    assert!(is_not_found(&error), "{error:?}");
    bob.call(&channel, set_muted).await.unwrap();
    let is_bob_muted = |participants: &[CallParticipant]| {
        let muted: Vec<_> = participants.iter().map(|p| p.is_muted).collect();
        muted == [false, true]
    };
    let seen = alice.sees(is_bob_muted).await;

    // Nor can an offer that is too large for the SFU stop it
    let negotiate = CallRequest::Negotiate(CallNegotiation {
        participant_id: b.participant_id,
        join_token: None,
        offer: CallSecret("a".repeat(1 << 20)),
        receive: BTreeMap::new(),
    });
    bob.call(&channel, negotiate).await.unwrap_err();
    assert!(a.hears(&b, TIMEOUT).await);

    // Calls go on without the host of a participant
    peer.kill();
    bob.wait_for_status(Status::Reconnecting).await;
    assert!(a.hears(&b, TIMEOUT).await);
    peer.run().await;
    bob.wait_for_status(Status::Connected).await;
    bob.log_in(PASSWORD).await.unwrap();
    let calls = bob.calls(&host.host).await;
    assert!(calls.is_available);
    assert_eq!(calls.calls.len(), 1);
    assert_eq!(calls.calls[0].call, seen.call);
    assert!(calls.calls[0].revision > seen.revision);

    let leave = CallRequest::Leave {
        participant_id: b.participant_id,
    };
    bob.call(&channel, leave).await.unwrap();
    alice.sees_in_call(&[&a]).await;
    let leave = CallRequest::Leave {
        participant_id: a.participant_id,
    };
    alice.call(&channel, leave).await.unwrap();
    bob.sees_in_call(&[]).await;
    assert_eq!(bob.calls(&host.host).await.calls, []);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn losing_access_ends_a_call() {
    let (host, _peer, mut alice, mut bob, channel) = start().await;
    let (mut a, b) = connect(&mut alice, &mut bob, &channel).await;
    let server_ref = alice.servers().await.remove(0);

    request!(
        alice,
        ClientWsRequest::MembershipsDelete {
            server_ref: server_ref.clone(),
            user_ref: bob.user_ref.clone(),
        },
        ClientWsReply::MembershipsDelete => ()
    );
    alice.sees_in_call(&[&a]).await;
    assert!(!a.hears(&b, Duration::from_secs(1)).await);
    let error = Caller::join(&bob, &channel, Some(b.participant_id), &[])
        .await
        .err()
        .unwrap();
    assert!(is_not_found(&error), "{error:?}");
    assert_eq!(bob.calls(&host.host).await.calls, []);

    alice.delete_server(server_ref).await;
    let set_muted = CallRequest::SetMuted {
        participant_id: a.participant_id,
        is_muted: true,
    };
    let error = alice.call(&channel, set_muted).await.unwrap_err();
    assert!(is_not_found(&error), "{error:?}");
    let left =
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM voice_channels")
            .fetch_one(&mut host.connect_database().await)
            .await
            .unwrap();
    assert_eq!(left, 0);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn calls_outlive_their_sfu_but_not_their_host() {
    let (mut host, _peer, mut alice, mut bob, channel) = start().await;
    let (a, b) = connect(&mut alice, &mut bob, &channel).await;

    host.kill_children();
    for (user, caller) in [(&mut alice, &a), (&mut bob, &b)] {
        let call = user
            .next_update(|update| match update {
                ClientWsUpdate::CallUpdated(ChannelCall { call, .. }) => {
                    call.filter(|call| call.sfu_id != caller.sfu_id)
                }
                _ => None,
            })
            .await;
        // Both keep their places meanwhile
        assert_eq!(call.participants.len(), 2);
    }
    let (id, streams) = (Some(a.participant_id), [b.stream.clone()]);
    let a = Caller::join(&alice, &channel, id, &streams).await.unwrap();
    let (id, streams) = (Some(b.participant_id), [a.stream.clone()]);
    let mut b = Caller::join(&bob, &channel, id, &streams).await.unwrap();
    assert!(b.hears(&a, TIMEOUT).await);

    host.kill();
    let addr = host.call_addr.unwrap();
    time::timeout(TIMEOUT, async {
        while StdUdpSocket::bind(addr).is_err() {
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the SFU should stop with its host");
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn hosts_have_no_calls_by_default() {
    let host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let kind = ServerChannelKind::Voice;
    let error = alice.create_channel_of(kind).await.unwrap_err();
    assert!(
        matches!(&error, Error::Host(error) if error.kind == HostErrorKind::BadRequest),
        "{error:?}"
    );
    assert!(!alice.calls(&host.host).await.is_available);
    let url = format!("{}/internal/sfu", host.host.api_url(false));
    let response = crate::user::http_client()
        .get(url)
        .header("connection", "upgrade")
        .header("upgrade", "websocket")
        .header("sec-websocket-version", "13")
        .header("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ==")
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 404);
}

fn is_not_found(error: &Error) -> bool {
    matches!(error, Error::Host(error) if error.kind == HostErrorKind::NotFound)
}
