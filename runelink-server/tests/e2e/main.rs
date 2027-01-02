//! End-to-end tests, which drive real hosts through the client SDK. Run them
//! with `make test-e2e`.

mod host;
mod peer;
#[macro_use]
mod user;
mod assets;
mod profiles;
mod reactions;
mod state_sync;

use std::time::Duration;

use ::time::OffsetDateTime;
use reqwest::StatusCode;
use runelink_client::{
    error::Error as HttpError,
    requests,
    ws::{Error, HostError, HostErrorKind, Status},
};
use runelink_types::{
    AssetRef, ClientWsConnectionState, ClientWsReply, ClientWsRequest,
    FederationWsRequest, FederationWsUpdate, MessageId, MessageRef, NewAsset,
    NewDmChannel, NewServer, NewServerMembership, NewServerMembershipFull,
    NewServerThread, ProfileRef, ServerId, ServerRef, ServerUpdate,
    ServerVisibility, TextChannelRef, User, UserRole, server::ServerMove,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};
use sqlx::Connection;
use tokio::{net::TcpListener, time};

use crate::{
    host::TestHost,
    peer::TestPeer,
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
    let refused = async |request| refusal(&bob, request).await;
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

    // HTTP replies say the same
    let result = requests::servers::fetch_by_id(
        &reqwest::Client::builder().no_proxy().build().unwrap(),
        &peer.host.api_url(false),
        &bob.access_token().await,
        &public,
    )
    .await;
    let (status, error) = http_refusal(result.map(drop));
    assert_eq!((status, error.kind), (StatusCode::BAD_GATEWAY, unreachable));
}

/// The requests about a resource that not everyone may see.
const RESOURCE_REQUESTS: [&str; 57] = [
    "memberships_get_members_by_server",
    "memberships_get_by_user_and_server",
    "memberships_create",
    "memberships_update",
    "memberships_update_profile",
    "memberships_delete",
    "servers_get_by_id",
    "servers_get_with_channels",
    "servers_get_preview",
    "servers_update",
    "servers_delete",
    "servers_move",
    "invites_create",
    "invites_get_by_server",
    "invites_update",
    "invites_revoke",
    "bans_create",
    "bans_get_by_server",
    "bans_delete",
    "channels_create",
    "channels_get_by_server",
    "channels_get_by_id",
    "channels_get_document",
    "channels_update",
    "channels_update_document",
    "channels_delete",
    "channels_move",
    "profiles_create",
    "profiles_get_by_ref",
    "profiles_update",
    "assets_create",
    "assets_complete",
    "assets_delete",
    "messages_create",
    "messages_get_by_text_channel",
    "messages_get_by_id",
    "messages_update",
    "messages_delete",
    "reactions_set",
    "reactions_get_users",
    "read_positions_get_by_text_channel",
    "read_positions_set",
    "read_positions_mark",
    "dm_channels_get_by_id",
    "dm_channels_update",
    "dm_memberships_get_members_by_dm_channel",
    "dm_memberships_create",
    "dm_memberships_update",
    "dm_memberships_delete",
    "threads_create",
    "threads_get_by_server",
    "threads_get_by_channel",
    "threads_get_by_id",
    "threads_update",
    "threads_delete",
    "threads_join",
    "threads_leave",
];

/// Makes a request about whichever of the resources it takes.
fn resource_request(
    name: &str,
    refs: &Value,
    user: &TestUser,
) -> ClientWsRequest {
    let user_ref = &user.user_ref;
    let update = json!({ "expected_updated_at": "2026-01-01T00:00:00Z" });
    let mut data = json!({
        "user_ref": user_ref,
        "new_membership": {
            "user_ref": user_ref,
            "server_ref": refs["server_ref"],
            "invite_code": "guess",
            "dm_channel_ref": refs["dm_channel_ref"],
            "role": "member",
        },
        "membership_update": { "role": "member" },
        "server_update": update,
        "server_move": { "index": 0 },
        "new_invite": {},
        "invite_code": "guess",
        "invite_update": { "expires_at": null },
        "target": { "host": user_ref.host, "user_name": user_ref.name },
        "new_channel": { "kind": "text", "title": "x" },
        "channel_update": update,
        "document_update": {
            "expected_updated_at": update["expected_updated_at"],
            "body": "x",
        },
        "channel_move": { "index": 0 },
        "new_profile": { "display_name": "x" },
        "profile_update": { "display_name": "x" },
        "new_asset": { "name": "x", "content_type": "text/plain", "size": 1 },
        "new_message": { "author": user_ref, "body": "x" },
        "message_update": update,
        "emoji": "👍",
        "reacted": true,
        "dm_channel_update": update,
        "new_thread": { "title": "x" },
        "thread_update": update,
    });
    data.as_object_mut()
        .unwrap()
        .extend(refs.as_object().unwrap().clone());
    // The only one that refuses fields it doesn't know
    if name == "messages_get_by_text_channel" {
        data = json!({ "text_channel_ref": refs["text_channel_ref"] });
    }
    serde_json::from_value(json!({ "type": name, "data": data })).unwrap()
}

async fn refusal(user: &TestUser, request: ClientWsRequest) -> HostError {
    match user.request(request).await {
        Err(Error::Host(error)) => error,
        result => panic!("expected a host error: {result:?}"),
    }
}

/// The errors of some of the same requests over HTTP, with their statuses.
async fn http_refusals(
    user: &TestUser,
    access_token: &str,
    refs: &Value,
) -> [(StatusCode, HostError); 6] {
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = user.user_ref.host.api_url(false);
    let server_ref = ServerRef::deserialize(&refs["server_ref"]).unwrap();
    let message_ref = MessageRef::deserialize(&refs["message_ref"]).unwrap();
    let profile_ref = ProfileRef::deserialize(&refs["profile_ref"]).unwrap();
    let asset_ref = AssetRef::deserialize(&refs["asset_ref"]).unwrap();
    let text_channel_ref =
        TextChannelRef::deserialize(&refs["text_channel_ref"]).unwrap();
    let new_asset = NewAsset {
        name: "x".into(),
        content_type: "text/plain".into(),
        size: 1,
    };
    let new_membership = NewServerMembership {
        user_ref: user.user_ref.clone(),
        server_ref: server_ref.clone(),
        invite_code: Some("guess".into()),
    };
    [
        requests::servers::fetch_by_id(
            &client,
            &url,
            access_token,
            &server_ref,
        )
        .await
        .map(drop),
        requests::messages::fetch_by_id(
            &client,
            &url,
            access_token,
            &message_ref,
        )
        .await
        .map(drop),
        requests::memberships::create(
            &client,
            &url,
            access_token,
            &new_membership,
        )
        .await
        .map(drop),
        requests::profiles::fetch_by_ref(
            &client,
            &url,
            access_token,
            &profile_ref,
        )
        .await
        .map(drop),
        requests::assets::create(
            &client,
            &url,
            access_token,
            &text_channel_ref,
            &new_asset,
        )
        .await
        .map(drop),
        requests::assets::complete(&client, &url, access_token, &asset_ref)
            .await
            .map(drop),
    ]
    .map(http_refusal)
}

fn http_refusal(result: Result<(), HttpError>) -> (StatusCode, HostError) {
    match result {
        Err(HttpError::Host { status, error }) => (status, error),
        result => panic!("expected a host error: {result:?}"),
    }
}

/// Whoever may not see a resource gets the same answer as for a missing one.
#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn hidden_resources_look_like_missing_ones() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;

    let channel = alice.create_channel_in(ServerVisibility::Private).await;
    let text_channel = channel.text_channel_ref().unwrap();
    let message = alice.send(&text_channel, "Hello").await;
    let new_thread = NewServerThread {
        starter_message_id: Some(message.id),
        starter_message: None,
        title: None,
        metadata: None,
        first_message: None,
    };
    let thread = request!(
        alice,
        ClientWsRequest::ThreadsCreate {
            channel_ref: channel.to_ref(),
            new_thread: Box::new(new_thread),
        },
        ClientWsReply::ThreadsCreate(created) => created.thread
    );
    let dm_channel = request!(
        alice,
        ClientWsRequest::DmChannelsCreate {
            new_dm_channel: NewDmChannel::Group {
                title: None,
                user_refs: vec![],
            },
            target_host: None,
        },
        ClientWsReply::DmChannelsCreate(dm_channel) => dm_channel
    );
    let dm_text_channel = dm_channel.text_channel_ref();
    let dm_message = alice.send(&dm_text_channel, "Hello").await;

    let missing = json!({ "host": host.host, "id": MessageId::new() });
    let missing = json!({
        "server_ref": missing,
        "channel_ref": missing,
        "thread_ref": missing,
        "dm_channel_ref": missing,
        "text_channel_ref": missing,
        "message_ref": missing,
        "profile_ref": missing,
        "asset_ref": missing,
        "host": host.host,
        "server_id": missing["id"],
    });
    let mut hidden = Vec::new();
    for (owner, text_channel_ref, message) in [
        (
            json!({ "server_id": channel.server_id }),
            text_channel,
            message,
        ),
        (
            json!({ "dm_channel_id": dm_channel.id }),
            dm_text_channel,
            dm_message,
        ),
    ] {
        let profile = alice
            .create_profile(
                &host.host,
                serde_json::from_value(owner.clone()).unwrap(),
                "Dana",
            )
            .await
            .unwrap();
        let asset = alice.upload(&text_channel_ref, "file").await;
        let mut refs = json!({
            "server_ref": channel.server_ref(),
            "channel_ref": channel.to_ref(),
            "thread_ref": thread.to_ref(),
            "dm_channel_ref": dm_channel.to_ref(),
            "text_channel_ref": text_channel_ref,
            "message_ref": message.to_ref(),
            "profile_ref": { "host": host.host, "id": profile.profile.id },
            "asset_ref": { "host": host.host, "id": asset.id },
            "host": host.host,
        });
        refs.as_object_mut()
            .unwrap()
            .extend(owner.as_object().unwrap().clone());
        hidden.push(refs);
    }

    let visitor = TestUser::connect(&host, "visitor");
    let bob = TestUser::sign_up(&host, "bob").await;
    let carol = TestUser::sign_up(&peer, "carol").await;
    let mut wrong = Vec::new();
    let bob_token = bob.access_token().await;
    let carol_token = carol.access_token().await;
    for (user, access_token, expected, expected_status) in [
        (
            &visitor,
            "",
            HostErrorKind::Unauthenticated,
            StatusCode::UNAUTHORIZED,
        ),
        (
            &bob,
            bob_token.as_str(),
            HostErrorKind::NotFound,
            StatusCode::NOT_FOUND,
        ),
        (
            &carol,
            carol_token.as_str(),
            HostErrorKind::NotFound,
            StatusCode::NOT_FOUND,
        ),
    ] {
        let unknown = http_refusals(user, access_token, &missing).await;
        for hidden in &hidden {
            let refused = http_refusals(user, access_token, hidden).await;
            assert_eq!(refused, unknown, "{}", user.user_ref);
            for (status, error) in refused {
                assert_eq!(
                    (status, error.kind),
                    (expected_status, expected.clone())
                );
            }
            for name in RESOURCE_REQUESTS {
                let request = |refs| resource_request(name, refs, user);
                let hidden = refusal(user, request(hidden)).await;
                let unknown = refusal(user, request(&missing)).await;
                if hidden.kind != expected || hidden != unknown {
                    wrong.push((name, &user.user_ref, hidden, unknown));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
}

/// Not even with a join that no real host sends.
#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn peers_cannot_tell_hidden_servers_from_missing_ones() {
    let host = TestHost::start().await;
    let peer = TestHost::start().await;
    let alice = TestUser::sign_up(&host, "alice").await;
    let hidden = alice.create_channel_in(ServerVisibility::Private).await;
    let mut connection = TestPeer::connect(&host, &peer).await;

    let user = |name: String| User {
        name,
        host: peer.host.clone(),
        display_name: None,
        role: UserRole::User,
        created_at: OffsetDateTime::UNIX_EPOCH,
        updated_at: OffsetDateTime::UNIX_EPOCH,
        synced_at: None,
    };
    let deleted = user("deleted".into());
    let update = FederationWsUpdate::RemoteUserDeleted(deleted.clone().into());
    connection.update(update).await;
    // More than an index can hold, even compressed
    let long_name = (0..300).map(|_| ServerId::new().to_string()).collect();

    for (user, code) in
        [(deleted, "not_found"), (user(long_name), "bad_request")]
    {
        let mut join = async |server_id| {
            let new_membership = NewServerMembershipFull {
                user: user.clone(),
                server_id,
                invite_code: Some("guess".into()),
            };
            let request =
                FederationWsRequest::MembershipsCreate { new_membership };
            connection
                .request(user.clone().into(), request)
                .await
                .unwrap_err()
        };
        let refused = join(hidden.server_id).await;
        assert_eq!(refused.code, code);
        assert_eq!(refused, join(ServerId::new()).await);
    }
}

/// A new request belongs in `RESOURCE_REQUESTS`, unless it isn't about a
/// resource, is only for host admins, leaves out what the user can't see, such
/// as `assets_get_urls`, or is only sent between hosts for one that is in there, such as
/// `read_positions_locate` for `read_positions_set`.
#[test]
fn every_request_about_a_resource_is_checked() {
    let others = |names: Vec<String>| -> Vec<String> {
        names
            .into_iter()
            .filter(|name| !RESOURCE_REQUESTS.contains(&name.as_str()))
            .collect()
    };
    assert_eq!(
        others(request_names::<ClientWsRequest>()),
        [
            "ping",
            "oidc_discovery",
            "oidc_jwks",
            "connection_state",
            "auth_signup",
            "auth_token_password",
            "auth_token_refresh",
            "auth_token_access",
            "auth_userinfo",
            "auth_register_client",
            "logins_get_all",
            "logins_create_api_token",
            "logins_update_api_token",
            "logins_create_password",
            "logins_delete",
            "login_sessions_get_all",
            "login_sessions_delete",
            "linked_accounts_get_all",
            "linked_accounts_create",
            "linked_accounts_log_in",
            "apps_preview_authorization",
            "apps_authorize",
            "users_create",
            "users_get_all",
            "users_get_by_ref",
            "users_update",
            "users_delete",
            "memberships_get_by_user",
            "servers_create",
            "servers_get_all",
            "servers_get_joined",
            "channels_get_all",
            "assets_get_urls",
            "assets_get_user_limits",
            "assets_update_user_limits",
            "assets_get_store_limits",
            "assets_update_store_limits",
            "dm_channels_create",
            "dm_memberships_get_by_user",
            "read_positions_get_all",
            "presence_status_update",
            "presence_typing_update",
        ]
    );
    assert_eq!(
        others(request_names::<FederationWsRequest>()),
        [
            "connection_state",
            "users_get_by_ref",
            "servers_create",
            "servers_get_all",
            "servers_get_joined",
            "channels_get_all",
            "profiles_get_by_id",
            "assets_get_urls",
            "dm_channels_create",
            "dm_memberships_cache",
            "read_positions_locate",
            "read_positions_get_summaries",
            "read_positions_get_latest",
            "presence_statuses_get",
            "presence_typing_get",
        ]
    );
}

/// The names of all requests of a kind, which the error for an unknown one
/// lists.
fn request_names<T: DeserializeOwned>() -> Vec<String> {
    let error = serde_json::from_value::<T>(json!({ "type": "" })).err();
    let error = error.unwrap().to_string();
    let (_, names) = error.split_once("expected one of ").unwrap();
    let names = names.split(", ");
    names.map(|name| name.trim_matches('`').into()).collect()
}
