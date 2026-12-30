use std::{iter, time::Duration};

use runelink_client::ws::{
    Connection, ConnectionOptions, Error, Status, TransportSecurity,
};
use runelink_types::{
    AuthTokenPasswordRequest, ClientWsReply, ClientWsRequest, ClientWsUpdate,
    Message, MessagePageQuery, NewMessage, NewServer, NewServerChannel,
    NewServerMembership, ReadPositionSummary, ServerChannel, ServerChannelKind,
    ServerRef, ServerVisibility, SignupRequest, TextChannelRef, UserRef,
    server::ServerMove,
};
use tokio::{sync::mpsc::UnboundedReceiver, time};

use crate::{TIMEOUT, host::TestHost};

pub const PASSWORD: &str = "correct horse battery staple";

/// Sends a request and takes the value out of the reply it expects.
macro_rules! request {
    ($user:expr, $request:expr, $reply:pat => $value:expr) => {
        match $user.request($request).await {
            Ok($reply) => $value,
            other => panic!("unexpected reply: {other:?}"),
        }
    };
}

/// A user's connection to their home host, through the client SDK.
pub struct TestUser {
    pub user_ref: UserRef,
    connection: Connection,
    updates: UnboundedReceiver<ClientWsUpdate>,
}

impl TestUser {
    /// Creates an account and logs in to it.
    pub async fn sign_up(host: &TestHost, name: &str) -> Self {
        let user = Self::connect(host, name);
        let signup = SignupRequest {
            name: name.into(),
            password: PASSWORD.into(),
        };
        request!(
            user,
            ClientWsRequest::AuthSignup(signup),
            ClientWsReply::AuthSignup(_) => ()
        );
        user.log_in(PASSWORD).await.unwrap();
        user
    }

    /// Creates a connection that isn't logged in.
    pub fn connect(host: &TestHost, name: &str) -> Self {
        let mut options = ConnectionOptions::host(host.host.clone());
        options.transport_security = TransportSecurity::InsecureOnly;
        options.reconnect_initial_delay = Duration::from_millis(100);
        options.reconnect_max_delay = Duration::from_millis(100);
        let connection = Connection::new(options).unwrap();
        Self {
            user_ref: UserRef::new(name.into(), host.host.clone()),
            updates: connection.updates(),
            connection,
        }
    }

    pub async fn log_in(&self, password: &str) -> Result<ClientWsReply, Error> {
        self.request(ClientWsRequest::AuthTokenPassword(
            AuthTokenPasswordRequest {
                username: self.user_ref.name.clone(),
                password: password.into(),
                scope: None,
                client_id: None,
                session_name: None,
            },
        ))
        .await
    }

    pub async fn request(
        &self,
        request: ClientWsRequest,
    ) -> Result<ClientWsReply, Error> {
        time::timeout(TIMEOUT, self.connection.request(request))
            .await
            .expect("the host didn't reply in time")
    }

    pub async fn wait_for_status(&self, status: Status) {
        let mut statuses = self.connection.status_changes();
        time::timeout(TIMEOUT, async {
            while statuses.recv().await.unwrap() != status {}
        })
        .await
        .unwrap_or_else(|_| panic!("the client wasn't {status:?} in time"));
    }

    /// Creates a public server on the user's home host, with a text channel.
    pub async fn create_channel(&self) -> ServerChannel {
        let new_server = NewServer {
            title: "Test server".into(),
            description: None,
            visibility: ServerVisibility::Public,
            discoverable: None,
            default_channels: false,
        };
        let server = request!(
            self,
            ClientWsRequest::ServersCreate {
                new_server,
                target_host: None,
            },
            ClientWsReply::ServersCreate(server) => server
        );
        let new_channel = NewServerChannel {
            kind: ServerChannelKind::Text,
            title: "general".into(),
            description: None,
            metadata: None,
            parent_channel_id: None,
        };
        request!(
            self,
            ClientWsRequest::ChannelsCreate {
                server_ref: server.to_ref(),
                new_channel,
            },
            ClientWsReply::ChannelsCreate(channel) => channel
        )
    }

    pub async fn join(&self, server_ref: ServerRef) {
        let new_membership = NewServerMembership {
            user_ref: self.user_ref.clone(),
            server_ref,
            invite_code: None,
        };
        request!(
            self,
            ClientWsRequest::MembershipsCreate { new_membership },
            ClientWsReply::MembershipsCreate(_) => ()
        )
    }

    /// The servers the user is in, in order.
    pub async fn servers(&self) -> Vec<ServerRef> {
        let memberships = request!(
            self,
            ClientWsRequest::MembershipsGetByUser {
                user_ref: self.user_ref.clone(),
            },
            ClientWsReply::MembershipsGetByUser(memberships) => memberships
        );
        memberships
            .into_iter()
            .map(|membership| membership.server.to_ref())
            .collect()
    }

    pub async fn delete_server(&self, server_ref: ServerRef) {
        request!(
            self,
            ClientWsRequest::ServersDelete { server_ref },
            ClientWsReply::ServersDelete => ()
        )
    }

    /// Whether the user has been told that a server was deleted, going by the
    /// updates received so far.
    pub fn heard_server_deleted(&mut self) -> bool {
        iter::from_fn(|| self.updates.try_recv().ok()).any(|update| {
            matches!(update, ClientWsUpdate::ServerDeleted { .. })
        })
    }

    /// Waits until a server is deleted.
    pub async fn next_server_deleted(&mut self) -> ServerRef {
        time::timeout(TIMEOUT, async {
            loop {
                let update = self.updates.recv().await.unwrap();
                if let ClientWsUpdate::ServerDeleted { server_ref } = update {
                    return server_ref;
                }
            }
        })
        .await
        .expect("no server was deleted in time")
    }

    pub async fn move_server(
        &self,
        server_ref: &ServerRef,
        index: u32,
    ) -> Vec<ServerRef> {
        request!(
            self,
            ClientWsRequest::ServersMove {
                server_ref: server_ref.clone(),
                server_move: ServerMove { index },
            },
            ClientWsReply::ServersMove(server_refs) => server_refs
        )
    }

    /// Waits until the user's servers are moved.
    pub async fn next_server_order(&mut self) -> Vec<ServerRef> {
        time::timeout(TIMEOUT, async {
            loop {
                let update = self.updates.recv().await.unwrap();
                if let ClientWsUpdate::ServersMoved { server_refs } = update {
                    return server_refs;
                }
            }
        })
        .await
        .expect("no servers were moved in time")
    }

    pub async fn send(&self, channel: &TextChannelRef, body: &str) -> Message {
        let new_message = NewMessage {
            author: self.user_ref.clone(),
            body: body.into(),
            reply_to: None,
            metadata: None,
            idempotency_key: None,
        };
        request!(
            self,
            ClientWsRequest::MessagesCreate {
                text_channel_ref: channel.clone(),
                new_message,
                mark_read: false,
            },
            ClientWsReply::MessagesCreate(message) => message
        )
    }

    /// Fetches a text channel's latest messages, newest first.
    pub async fn messages(&self, channel: &TextChannelRef) -> Vec<Message> {
        request!(
            self,
            ClientWsRequest::MessagesGetByTextChannel {
                text_channel_ref: channel.clone(),
                page: MessagePageQuery::default(),
            },
            ClientWsReply::MessagesGetByTextChannel(page) => page.messages
        )
    }

    /// Waits for the next live message.
    pub async fn next_message(&mut self) -> Message {
        time::timeout(TIMEOUT, async {
            loop {
                let update = self.updates.recv().await.unwrap();
                if let ClientWsUpdate::MessageUpserted(message) = update {
                    return message;
                }
            }
        })
        .await
        .expect("no message arrived in time")
    }

    pub async fn read_positions(&self) -> Vec<ReadPositionSummary> {
        request!(
            self,
            ClientWsRequest::ReadPositionsGetAll,
            ClientWsReply::ReadPositionsGetAll(summaries) => summaries
        )
    }

    /// Waits until the host says to get the read positions again.
    pub async fn wait_for_stale_read_positions(&mut self) {
        time::timeout(TIMEOUT, async {
            while self.updates.recv().await.unwrap()
                != ClientWsUpdate::ReadPositionsStale
            {}
        })
        .await
        .expect("the read positions weren't stale in time")
    }
}
