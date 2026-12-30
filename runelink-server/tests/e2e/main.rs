//! End-to-end tests, which drive real hosts through the client SDK. Run them
//! with `make test-e2e`.

mod host;
#[macro_use]
mod user;
mod assets;
mod profiles;
mod reactions;
mod state_sync;

use std::time::Duration;

use ::time::OffsetDateTime;
use runelink_client::ws::{Error, HostErrorKind, Status};
use runelink_types::{
    ClientWsConnectionState, ClientWsReply, ClientWsRequest, NewServer,
    NewServerMembership, ServerId, ServerRef, ServerUpdate, ServerVisibility,
    server::ServerMove,
};
use serde_json::json;
use sqlx::Connection;
use tokio::{net::TcpListener, time};

use crate::{
    host::TestHost,
    user::{PASSWORD, TestUser},
};

/// The longest to wait for anything a host should do.
const TIMEOUT: Duration = Duration::from_secs(30);

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn users_sign_up_and_log_in() {
    let host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;

    let other_device = TestUser::connect(&host, "alice");
    let error = other_device.log_in("wrong password").await.unwrap_err();
    assert!(
        matches!(&error, Error::Host(error) if error.kind == HostErrorKind::Unauthenticated),
        "{error:?}"
    );
    let state = request!(
        other_device,
        ClientWsRequest::ConnectionState,
        ClientWsReply::ConnectionState(state) => state
    );
    assert_eq!(state, ClientWsConnectionState::Unauthenticated);

    other_device.log_in(PASSWORD).await.unwrap();
    let state = request!(
        other_device,
        ClientWsRequest::ConnectionState,
        ClientWsReply::ConnectionState(state) => state
    );
    let user_ref = alice.user_ref.clone();
    assert_eq!(state, ClientWsConnectionState::Authenticated { user_ref });
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn members_receive_messages() {
    let host = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let mut bob = TestUser::sign_up(&host, "bob").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    bob.join(channel.server_ref()).await;

    let message = alice.send(&text_channel, "Hello").await;
    assert_eq!(message.content.body(), Some("Hello"));
    assert_eq!(bob.next_message().await, message);
    assert_eq!(bob.messages(&text_channel).await, [message]);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn members_on_other_hosts_send_and_receive_messages() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    let mut alice = TestUser::sign_up(&host, "alice").await;
    let mut bob = TestUser::sign_up(&peer, "bob").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    bob.join(channel.server_ref()).await;

    let hello = alice.send(&text_channel, "Hello").await;
    assert_eq!(alice.next_message().await, hello);
    assert_eq!(bob.next_message().await, hello);

    let reply = bob.send(&text_channel, "Hi").await;
    assert_eq!(alice.next_message().await, reply);
    assert_eq!(bob.next_message().await, reply);
    assert_eq!(bob.messages(&text_channel).await, [reply, hello]);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn members_reconnect_after_their_home_host_crashes() {
    let host = TestHost::start().await;
    let mut peer = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let mut bob = TestUser::sign_up(&peer, "bob").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    bob.join(channel.server_ref()).await;

    peer.kill();
    bob.wait_for_status(Status::Reconnecting).await;
    let missed = alice.send(&text_channel, "Are you there?").await;

    // The client reconnects on its own, but each connection has to log in
    peer.run().await;
    bob.wait_for_status(Status::Connected).await;
    bob.log_in(PASSWORD).await.unwrap();

    let message = alice.send(&text_channel, "Welcome back").await;
    // The missed message may also still arrive, before this one
    while bob.next_message().await != message {}
    assert_eq!(bob.messages(&text_channel).await, [message, missed]);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn members_get_read_positions_once_an_unreachable_host_is_back() {
    let mut host = TestHost::start().await;
    let peer = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let mut bob = TestUser::sign_up(&peer, "bob").await;
    let channel = alice.create_channel().await;
    let text_channel = channel.text_channel_ref().unwrap();
    bob.join(channel.server_ref()).await;
    alice.send(&text_channel, "Hello").await;
    bob.next_message().await;

    host.kill();
    assert_eq!(bob.read_positions().await, []);

    host.run().await;
    // The hosts' first connection may have made them stale before too
    let summaries = loop {
        bob.wait_for_stale_read_positions().await;
        let summaries = bob.read_positions().await;
        if !summaries.is_empty() {
            break summaries;
        }
    };
    assert_eq!(summaries.len(), 1);
    assert_eq!(summaries[0].text_channel_ref, text_channel);
    assert_eq!(summaries[0].unread_count, 1);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn hosts_forget_remote_servers_that_no_user_is_in() {
    let host = TestHost::start().await;
    let mut peer = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let bob = TestUser::sign_up(&peer, "bob").await;
    let left = alice.create_channel().await;
    let joined = alice.create_channel().await;
    bob.join(left.server_ref()).await;
    bob.join(joined.server_ref()).await;
    request!(
        bob,
        ClientWsRequest::MembershipsDelete {
            server_ref: left.server_ref(),
            user_ref: bob.user_ref.clone(),
        },
        ClientWsReply::MembershipsDelete => ()
    );

    // Hosts tell each other who is in their servers when they connect
    peer.kill();
    bob.wait_for_status(Status::Reconnecting).await;
    peer.run().await;
    bob.wait_for_status(Status::Connected).await;
    bob.log_in(PASSWORD).await.unwrap();
    bob.messages(&joined.text_channel_ref().unwrap()).await;

    let cached = sqlx::query_scalar::<_, ServerId>(
        "SELECT id FROM cached_remote_servers",
    )
    .fetch_all(&mut peer.connect_database().await)
    .await
    .unwrap();
    assert_eq!(cached, [joined.server_id]);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn servers_stay_in_the_order_a_user_moves_them_to() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let mut other_device = TestUser::connect(&host, "alice");
    other_device.log_in(PASSWORD).await.unwrap();
    let bob = TestUser::sign_up(&peer, "bob").await;

    let first = alice.create_channel().await.server_ref();
    let second = alice.create_channel().await.server_ref();
    let remote = bob.create_channel().await.server_ref();
    alice.join(remote.clone()).await;
    let carol = TestUser::sign_up(&host, "carol").await;
    carol.join(first.clone()).await;
    carol.join(second.clone()).await;
    let joined = [first.clone(), second.clone(), remote.clone()];
    assert_eq!(alice.servers().await, joined);

    let moved = [remote.clone(), first.clone(), second.clone()];
    assert_eq!(alice.move_server(&remote, 0).await, moved);
    assert_eq!(other_device.next_server_order().await, moved);
    assert_eq!(alice.servers().await, moved);

    // Servers joined later come last, and can be moved like the others.
    let third = alice.create_channel().await.server_ref();
    let order = [remote.clone(), first.clone(), second.clone(), third.clone()];
    assert_eq!(alice.servers().await, order);
    let order = [remote, second.clone(), third, first.clone()];
    assert_eq!(alice.move_server(&first, u32::MAX).await, order);
    assert_eq!(alice.servers().await, order);

    // The order is only the user's own.
    assert_eq!(carol.servers().await, [first.clone(), second]);
    let error = bob
        .request(ClientWsRequest::ServersMove {
            server_ref: first,
            server_move: ServerMove { index: 0 },
        })
        .await
        .unwrap_err();
    assert!(
        matches!(&error, Error::Host(error) if error.kind == HostErrorKind::NotFound),
        "{error:?}"
    );
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn members_hear_of_a_deleted_server_once_their_host_forgot_it() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let mut bob = TestUser::sign_up(&peer, "bob").await;
    let server_ref = alice.create_channel().await.server_ref();
    bob.join(server_ref.clone()).await;

    // Holds up the deletion on bob's host
    let mut database = peer.connect_database().await;
    let mut lock = database.begin().await.unwrap();
    sqlx::query("LOCK TABLE cached_remote_servers IN SHARE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    alice.delete_server(server_ref.clone()).await;
    time::timeout(TIMEOUT, async {
        let is_held_up = "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted
            AND relation = 'cached_remote_servers'::regclass
            AND database = (SELECT oid FROM pg_database
                WHERE datname = current_database()))";
        while !sqlx::query_scalar::<_, bool>(is_held_up)
            .fetch_one(&mut *lock)
            .await
            .unwrap()
        {
            time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the server wasn't deleted in time");
    // An update sent before this reply has arrived by now
    assert!(bob.servers().await.contains(&server_ref));
    assert!(!bob.heard_server_deleted());

    lock.commit().await.unwrap();
    assert_eq!(bob.next_server_deleted().await, server_ref);
    assert_eq!(bob.servers().await, []);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn requests_are_sent_once_their_host_connects_to_this_one() {
    let host = TestHost::start().await;
    let mut peer = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let channel = alice.create_channel().await;

    // Something in the peer's place accepts the host's connection, but never
    // answers
    peer.kill();
    let peer_host = peer.host.clone();
    let listener = TcpListener::bind(peer_host.as_str()).await.unwrap();
    let request = tokio::spawn(async move {
        alice
            .request(ClientWsRequest::ServersGetAll {
                target_host: Some(peer_host),
            })
            .await
    });
    let _unanswered = listener.accept().await.unwrap();
    drop(listener);

    peer.run().await;
    let bob = TestUser::sign_up(&peer, "bob").await;
    bob.join(channel.server_ref()).await;
    time::timeout(Duration::from_secs(1), request)
        .await
        .expect("the request should be sent on the peer's connection")
        .unwrap()
        .unwrap();
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn users_load_only_the_servers_they_are_in() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let bob = TestUser::sign_up(&peer, "bob").await;
    let mut joined = Vec::new();
    for _ in 0..2 {
        let channel = alice.create_channel().await;
        let threads = [alice.create_thread(&channel).await];
        bob.join(channel.server_ref()).await;
        joined.push((channel, threads.to_vec()));
    }
    alice.create_channel().await;
    let own = vec![(bob.create_channel().await, Vec::new())];

    for (target_host, expected) in
        [(None, own), (Some(host.host.clone()), joined)]
    {
        let servers = bob.joined_servers(target_host).await;
        assert_eq!(servers.len(), expected.len());
        for (channel, threads) in expected {
            let joined = servers
                .iter()
                .find(|joined| joined.server.id == channel.server_id)
                .unwrap();
            assert_eq!(joined.server.to_ref(), channel.server_ref());
            assert_eq!(joined.channels, [channel]);
            assert_eq!(joined.threads, threads);
        }
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn errors_say_what_went_wrong_across_hosts() {
    let mut host = TestHost::start().await;
    let peer = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let bob = TestUser::sign_up(&peer, "bob").await;
    let public = alice.create_channel().await.server_ref();
    bob.join(public.clone()).await;
    let private = request!(
        alice,
        ClientWsRequest::ServersCreate {
            new_server: NewServer {
                title: "Private".into(),
                description: None,
                visibility: ServerVisibility::Private,
                discoverable: None,
                default_channels: false,
            },
            target_host: None,
        },
        ClientWsReply::ServersCreate(server) => server.to_ref()
    );
    let refused = async |request| match bob.request(request).await {
        Err(Error::Host(error)) => error,
        result => panic!("expected a host error: {result:?}"),
    };
    let rename =
        |server_ref: &ServerRef, title: &str| ClientWsRequest::ServersUpdate {
            server_ref: server_ref.clone(),
            server_update: ServerUpdate {
                title: Some(title.into()),
                description: None,
                visibility: None,
                discoverable: None,
                expected_updated_at: OffsetDateTime::UNIX_EPOCH,
            },
        };

    let error = refused(rename(&public, "Bob's")).await;
    assert_eq!(error.kind, HostErrorKind::Forbidden);

    // Nothing tells a private server from a missing one
    let missing = ServerRef::new(host.host.clone(), ServerId::new());
    let requests = |server_ref: &ServerRef| {
        [
            rename(server_ref, "Bob's"),
            ClientWsRequest::ServersGetById {
                server_ref: server_ref.clone(),
            },
            ClientWsRequest::MembershipsCreate {
                new_membership: NewServerMembership {
                    user_ref: bob.user_ref.clone(),
                    server_ref: server_ref.clone(),
                    invite_code: Some("guess".into()),
                },
            },
        ]
    };
    for (hidden, unknown) in
        requests(&private).into_iter().zip(requests(&missing))
    {
        let (hidden, unknown) = (refused(hidden).await, refused(unknown).await);
        assert_eq!(hidden.kind, HostErrorKind::NotFound);
        assert_eq!(unknown.kind, hidden.kind);
        assert_eq!(unknown.message, hidden.message);
    }

    let new_server = NewServer {
        title: "x".repeat(5_000),
        description: None,
        visibility: ServerVisibility::Public,
        discoverable: None,
        default_channels: false,
    };
    let error = refused(ClientWsRequest::ServersCreate {
        new_server,
        target_host: Some(host.host.clone()),
    })
    .await;
    assert_eq!(error.kind, HostErrorKind::BadRequest);
    assert_eq!(error.details, Some(json!({ "field": "title" })));

    host.kill();
    let error = refused(rename(&public, "Bob's")).await;
    let unreachable = HostErrorKind::PeerUnreachable {
        host: host.host.clone(),
    };
    assert_eq!(error.kind, unreachable);
}
