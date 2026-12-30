//! What a host has cached of another becomes right again after it missed an
//! update or failed to apply it.

use std::time::Duration;

use runelink_client::ws::Status;
use runelink_types::{
    ClientWsReply, ClientWsRequest, ClientWsUpdate, DmChannel, DmChannelRole,
    DmChannelUpdate, NewDmChannel, NewServer, ProfileUpdate, Server,
    ServerRole, ServerUpdate, ServerVisibility, UserUpdate,
    dm_channel::DmChannelMembershipUpdate, server::ServerMembershipUpdate,
};
use sqlx::PgConnection;
use tokio::time;

use crate::{
    TIMEOUT,
    host::TestHost,
    user::{PASSWORD, TestUser},
};

/// What alice, on one host, shares with bob, on another, whose host caches it.
struct Shared {
    alice: TestUser,
    bob: TestUser,
    /// The database of bob's host.
    database: PgConnection,
    server: Server,
    older_dm: DmChannel,
    newer_dm: DmChannel,
}

/// What bob's host has cached.
#[derive(Debug, PartialEq)]
struct Cached {
    alice_display_name: Option<String>,
    servers: Vec<(Server, ServerRole)>,
    /// Latest message first.
    dm_channels: Vec<(DmChannel, DmChannelRole)>,
}

impl Shared {
    async fn new(host: &TestHost, peer: &TestHost) -> Self {
        let alice = TestUser::sign_up(host, "alice").await;
        let bob = TestUser::sign_up(peer, "bob").await;
        // So that bob's host has a record of her
        alice.join(bob.create_channel().await.server_ref()).await;
        let server = Self::join_new_server(&alice, &bob).await;
        let older_dm = Self::create_dm(&alice, &bob).await;
        let newer_dm = Self::create_dm(&alice, &bob).await;
        Self {
            alice,
            bob,
            database: peer.connect_database().await,
            server,
            older_dm,
            newer_dm,
        }
    }

    async fn join_new_server(alice: &TestUser, bob: &TestUser) -> Server {
        let server_ref = alice.create_channel().await.server_ref();
        bob.join(server_ref.clone()).await;
        bob.server_memberships()
            .await
            .into_iter()
            .find(|membership| membership.server.to_ref() == server_ref)
            .expect("bob should be in the server")
            .server
    }

    async fn create_dm(alice: &TestUser, bob: &TestUser) -> DmChannel {
        let new_dm_channel = NewDmChannel::Group {
            title: None,
            user_refs: vec![bob.user_ref.clone()],
        };
        request!(
            alice,
            ClientWsRequest::DmChannelsCreate {
                new_dm_channel,
                target_host: None,
            },
            ClientWsReply::DmChannelsCreate(dm_channel) => dm_channel
        )
    }

    /// Changes everything that bob's host has cached, other than `newer_dm`,
    /// ending with a message.
    async fn change(&mut self) {
        let (alice, bob) = (&self.alice, &self.bob);
        rename(alice, "Alice").await;
        self.server = request!(
            alice,
            ClientWsRequest::ServersUpdate {
                server_ref: self.server.to_ref(),
                server_update: ServerUpdate {
                    expected_updated_at: self.server.updated_at,
                    title: Some("Renamed".into()),
                    description: Some(Some("Described".into())),
                    visibility: Some(ServerVisibility::Private),
                    discoverable: None,
                },
            },
            ClientWsReply::ServersUpdate(server) => server
        );
        request!(
            alice,
            ClientWsRequest::MembershipsUpdate {
                server_ref: self.server.to_ref(),
                user_ref: bob.user_ref.clone(),
                membership_update: ServerMembershipUpdate {
                    role: ServerRole::Admin,
                },
            },
            ClientWsReply::MembershipsUpdate(_) => ()
        );
        self.older_dm = request!(
            alice,
            ClientWsRequest::DmChannelsUpdate {
                dm_channel_ref: self.older_dm.to_ref(),
                dm_channel_update: DmChannelUpdate {
                    expected_updated_at: self.older_dm.updated_at,
                    title: Some(Some("Plans".into())),
                },
            },
            ClientWsReply::DmChannelsUpdate(dm_channel) => dm_channel
        );
        request!(
            alice,
            ClientWsRequest::DmMembershipsUpdate {
                dm_channel_ref: self.older_dm.to_ref(),
                user_ref: bob.user_ref.clone(),
                membership_update: DmChannelMembershipUpdate {
                    role: DmChannelRole::Admin,
                },
            },
            ClientWsReply::DmMembershipsUpdate(_) => ()
        );
        alice.send(&self.older_dm.text_channel_ref(), "Hello").await;
    }

    /// What bob's host should have cached after [`Self::change`], along with
    /// `servers` that he is in too.
    fn changed(&self, servers: impl IntoIterator<Item = Server>) -> Cached {
        let servers = servers
            .into_iter()
            .map(|server| (server, ServerRole::Member));
        Cached {
            alice_display_name: Some("Alice".into()),
            servers: [(self.server.clone(), ServerRole::Admin)]
                .into_iter()
                .chain(servers)
                .collect(),
            dm_channels: vec![
                (self.older_dm.clone(), DmChannelRole::Admin),
                (self.newer_dm.clone(), DmChannelRole::Member),
            ],
        }
    }

    async fn cached(&mut self) -> Cached {
        // Clients ask alice's own host for it
        let alice_display_name = sqlx::query_scalar(
            "SELECT display_name FROM users
            WHERE host = $1 AND name = 'alice'",
        )
        .bind(self.alice.user_ref.host.as_str())
        .fetch_one(&mut self.database)
        .await
        .unwrap();
        let dm_memberships = request!(
            self.bob,
            ClientWsRequest::DmMembershipsGetByUser {
                user_ref: self.bob.user_ref.clone(),
            },
            ClientWsReply::DmMembershipsGetByUser(memberships) => memberships
        );
        Cached {
            alice_display_name,
            servers: self
                .bob
                .server_memberships()
                .await
                .into_iter()
                .filter(|membership| {
                    membership.server.host == self.alice.user_ref.host
                })
                .map(|membership| (membership.server, membership.role))
                .collect(),
            dm_channels: dm_memberships
                .into_iter()
                .map(|membership| (membership.dm_channel, membership.role))
                .collect(),
        }
    }

    async fn wait_until_cached(&mut self, expected: Cached) {
        let wait = async {
            while self.cached().await != expected {
                time::sleep(Duration::from_millis(50)).await;
            }
        };
        // Longer than until the first check after a host starts
        if time::timeout(2 * TIMEOUT, wait).await.is_err() {
            assert_eq!(self.cached().await, expected);
        }
    }

    async fn stop(&self, peer: &mut TestHost) {
        peer.kill();
        self.bob.wait_for_status(Status::Reconnecting).await;
    }

    /// Runs bob's host again, and connects the hosts.
    async fn run(&self, peer: &mut TestHost) {
        peer.run().await;
        self.bob.wait_for_status(Status::Connected).await;
        self.bob.log_in(PASSWORD).await.unwrap();
        self.bob.messages(&self.newer_dm.text_channel_ref()).await;
    }
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn hosts_catch_up_on_what_changed_while_they_were_down() {
    let host = TestHost::start().await;
    let mut peer = TestHost::start().await;
    let mut shared = Shared::new(&host, &peer).await;
    let joined = Shared::join_new_server(&shared.alice, &shared.bob).await;

    shared.stop(&mut peer).await;
    shared.change().await;
    // As if bob's host went down before it heard that he joined and was added
    for statement in [
        "WITH joined AS (
            DELETE FROM cached_remote_servers WHERE title = 'Test server'
            AND id = $1 RETURNING host, id
        )
        INSERT INTO pending_remote_joins (
            user_name, user_host, server_host, server_id
        )
        SELECT name, users.host, joined.host, joined.id
        FROM users, joined WHERE name = 'bob'",
        "UPDATE user_remote_dm_channel_memberships SET announced = FALSE
        WHERE remote_dm_channel_id = $1",
    ]
    .into_iter()
    .zip([joined.id.as_uuid(), shared.newer_dm.id.as_uuid()])
    .map(|(sql, id)| sqlx::query(sql).bind(id))
    {
        let result = statement.execute(&mut shared.database).await.unwrap();
        assert_eq!(result.rows_affected(), 1);
    }

    shared.run(&mut peer).await;
    let expected = shared.changed([joined]);
    shared.wait_until_cached(expected).await;
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn hosts_catch_up_on_updates_they_failed_to_apply() {
    let host = TestHost::start().await;
    let mut peer = TestHost::start().await;
    let mut shared = Shared::new(&host, &peer).await;
    let unchanged = Shared::join_new_server(&shared.alice, &shared.bob).await;

    request!(
        shared.bob,
        ClientWsRequest::MembershipsUpdateProfile {
            server_ref: shared.server.to_ref(),
            user_ref: shared.bob.user_ref.clone(),
            profile_update: ProfileUpdate {
                display_name: Some(Some("Captain".into())),
                bio: None,
            },
        },
        ClientWsReply::MembershipsUpdateProfile(_) => ()
    );

    // The first check comes some time after a host starts.
    shared.stop(&mut peer).await;
    shared.run(&mut peer).await;
    fail_updates(&mut shared.database).await;
    shared.bob.updates();
    let before = shared.cached().await;
    shared.change().await;
    // The updates were sent before it.
    shared.bob.next_message().await;
    assert_eq!(shared.cached().await, before);
    sqlx::raw_sql("DROP FUNCTION fail_update CASCADE")
        .execute(&mut shared.database)
        .await
        .unwrap();

    let expected = shared.changed([unchanged]);
    shared.wait_until_cached(expected).await;
    let mut heard = Vec::new();
    for update in shared.bob.updates() {
        heard.push(match update {
            ClientWsUpdate::UserUpserted(user) => user.name,
            ClientWsUpdate::ServerUpserted(server) => server.title,
            ClientWsUpdate::MembershipUpserted(membership) => {
                let profile = membership.profile.unwrap();
                format!(
                    "{} in {}",
                    profile.display_name.unwrap(),
                    membership.server.title
                )
            }
            ClientWsUpdate::DmChannelUpserted(dm_channel) => {
                dm_channel.title().unwrap().into()
            }
            ClientWsUpdate::DmMembershipUpserted(membership) => {
                let title = membership.dm_channel.title().unwrap();
                format!("{} in {title}", membership.user.name)
            }
            _ => continue,
        });
    }
    assert_eq!(
        heard,
        [
            "alice",
            "Renamed",
            "Captain in Renamed",
            "Plans",
            "bob in Plans"
        ]
    );
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn servers_are_listed_for_creators_whose_host_lacks_an_older_one() {
    let host = TestHost::start().await;
    let mut peer = TestHost::start().await;
    let mut shared = Shared::new(&host, &peer).await;

    shared.stop(&mut peer).await;
    // As if bob's host was restored from a backup made before he joined
    sqlx::query("DELETE FROM cached_remote_servers")
        .execute(&mut shared.database)
        .await
        .unwrap();
    peer.run().await;
    shared.bob.wait_for_status(Status::Connected).await;
    shared.bob.log_in(PASSWORD).await.unwrap();

    // Connects the hosts, so the older membership is sent before the new one
    let created = request!(
        shared.bob,
        ClientWsRequest::ServersCreate {
            new_server: NewServer {
                title: "Created".into(),
                description: None,
                visibility: ServerVisibility::Public,
                discoverable: None,
                default_channels: false,
            },
            target_host: Some(host.host.clone()),
        },
        ClientWsReply::ServersCreate(server) => server
    );
    let servers = shared.cached().await.servers;
    assert_eq!(servers, [(created, ServerRole::Admin)]);
}

#[tokio::test]
#[ignore = "requires PostgreSQL, so make test-e2e runs it"]
async fn limited_hosts_only_correct_what_is_cached_of_allowed_users() {
    let mut host = TestHost::start().await;
    let mut peer = TestHost::start().await;
    let mut shared = Shared::new(&host, &peer).await;
    let mallory = TestUser::sign_up(&host, "mallory").await;
    mallory
        .join(shared.bob.create_channel().await.server_ref())
        .await;

    shared.stop(&mut peer).await;
    rename(&mallory, "Mallory").await;
    shared.change().await;
    let allowed =
        [&shared.alice, &shared.bob].map(|user| user.user_ref.to_string());
    host.restart_with(|config| {
        format!("{config}allowed_users = {allowed:?}\n")
    })
    .await;

    shared.run(&mut peer).await;
    let expected = shared.changed([]);
    shared.wait_until_cached(expected).await;
    // Users are sent before the rest
    let display_name: Option<String> = sqlx::query_scalar(
        "SELECT display_name FROM users WHERE name = 'mallory'",
    )
    .fetch_one(&mut shared.database)
    .await
    .unwrap();
    assert_eq!(display_name, None);
}

async fn rename(user: &TestUser, display_name: &str) {
    request!(
        user,
        ClientWsRequest::UsersUpdate {
            user_ref: user.user_ref.clone(),
            user_update: UserUpdate {
                display_name: Some(Some(display_name.into())),
                bio: None,
            },
        },
        ClientWsReply::UsersUpdate(_) => ()
    );
}

/// Makes updates to anything cached fail until `fail_update` is dropped.
async fn fail_updates(database: &mut PgConnection) {
    sqlx::raw_sql(
        "CREATE FUNCTION fail_update() RETURNS TRIGGER LANGUAGE plpgsql AS $$
            BEGIN RAISE EXCEPTION 'refused by the test'; END $$;
        CREATE TRIGGER fail_update BEFORE UPDATE ON users
            FOR EACH ROW EXECUTE FUNCTION fail_update();
        CREATE TRIGGER fail_update BEFORE UPDATE ON cached_remote_servers
            FOR EACH ROW EXECUTE FUNCTION fail_update();
        CREATE TRIGGER fail_update BEFORE UPDATE ON cached_remote_dm_channels
            FOR EACH ROW EXECUTE FUNCTION fail_update();",
    )
    .execute(database)
    .await
    .unwrap();
}
