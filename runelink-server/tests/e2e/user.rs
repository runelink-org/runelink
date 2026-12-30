use std::{iter, time::Duration};

use runelink_client::{
    requests,
    ws::{Connection, ConnectionOptions, Error, Status, TransportSecurity},
};
use runelink_types::{
    Asset, AssetId, AssetRef, AssetStoreLimits, AssetStoreLimitsUpdate,
    AssetUpload, AssetUrl, AssetUrls, AuthTokenPasswordRequest, ClientWsReply,
    ClientWsRequest, ClientWsUpdate, DmChannel, DmChannelMembership,
    DmChannelRole, Host, Message, MessagePageQuery, MessageUpdate, NewAsset,
    NewDmChannel, NewDmChannelMembership, NewMessage, NewServer,
    NewServerChannel, NewServerMembership, ReadPositionSummary, ServerChannel,
    ServerChannelKind, ServerMembership, ServerRef, ServerVisibility,
    SignupRequest, TextChannelRef, TokenResponse, UserAssetLimits,
    UserAssetLimitsUpdate, UserRef,
    server::{JoinedServer, ServerMove},
    thread::{NewServerThread, ServerThread},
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

pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

/// Sends a file to the URL of an upload.
pub async fn put(url: &str, file: &str) -> Result<(), runelink_client::Error> {
    let size = file.len() as u64;
    requests::assets::send_file(&http_client(), url, size, file.to_owned())
        .await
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

    /// Logs in again and returns the new tokens.
    pub async fn tokens(&self) -> TokenResponse {
        match self.log_in(PASSWORD).await.unwrap() {
            ClientWsReply::AuthToken(tokens) => tokens,
            reply => panic!("unexpected reply: {reply:?}"),
        }
    }

    pub async fn request(
        &self,
        request: ClientWsRequest,
    ) -> Result<ClientWsReply, Error> {
        time::timeout(TIMEOUT, self.connection.request(request))
            .await
            .expect("the host didn't reply in time")
    }

    /// Waits for the next update that has a value.
    pub async fn next_update<T>(
        &mut self,
        pick: impl Fn(ClientWsUpdate) -> Option<T>,
    ) -> T {
        time::timeout(TIMEOUT, async {
            loop {
                if let Some(value) = pick(self.updates.recv().await.unwrap()) {
                    return value;
                }
            }
        })
        .await
        .expect("the update didn't arrive in time")
    }

    /// Creates a one-to-one DM channel with another user, on `host`.
    pub async fn create_dm(
        &self,
        user_ref: &UserRef,
        host: &Host,
    ) -> Result<ClientWsReply, Error> {
        self.request(ClientWsRequest::DmChannelsCreate {
            new_dm_channel: NewDmChannel::OneToOne {
                user_ref: user_ref.clone(),
            },
            target_host: Some(host.clone()),
        })
        .await
    }

    /// Creates a group DM channel on the user's home host.
    pub async fn create_group(&self, title: &str) -> DmChannel {
        let new_dm_channel = NewDmChannel::Group {
            title: Some(title.into()),
            user_refs: Vec::new(),
        };
        request!(
            self,
            ClientWsRequest::DmChannelsCreate {
                new_dm_channel,
                target_host: None,
            },
            ClientWsReply::DmChannelsCreate(dm_channel) => dm_channel
        )
    }

    /// Adds a member to a group DM channel.
    pub async fn add_member(
        &self,
        group: &DmChannel,
        user_ref: &UserRef,
    ) -> Result<ClientWsReply, Error> {
        self.request(ClientWsRequest::DmMembershipsCreate {
            new_membership: NewDmChannelMembership {
                dm_channel_ref: group.to_ref(),
                user_ref: user_ref.clone(),
                role: DmChannelRole::Member,
            },
        })
        .await
    }

    pub async fn look_up(&self, user_ref: &UserRef) -> Result<UserRef, Error> {
        let request = ClientWsRequest::UsersGetByRef {
            user_ref: user_ref.clone(),
        };
        match self.request(request).await? {
            ClientWsReply::UsersGetByRef(profile) => Ok(profile.user.into()),
            reply => panic!("unexpected reply: {reply:?}"),
        }
    }

    pub async fn dm_channels(&self) -> Vec<DmChannelMembership> {
        request!(
            self,
            ClientWsRequest::DmMembershipsGetByUser {
                user_ref: self.user_ref.clone(),
            },
            ClientWsReply::DmMembershipsGetByUser(memberships) => memberships
        )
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

    pub async fn server_memberships(&self) -> Vec<ServerMembership> {
        request!(
            self,
            ClientWsRequest::MembershipsGetByUser {
                user_ref: self.user_ref.clone(),
            },
            ClientWsReply::MembershipsGetByUser(memberships) => memberships
        )
    }

    /// The servers the user is in, in order.
    pub async fn servers(&self) -> Vec<ServerRef> {
        self.server_memberships()
            .await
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
        self.updates().iter().any(|update| {
            matches!(update, ClientWsUpdate::ServerDeleted { .. })
        })
    }

    /// Takes the updates received so far.
    pub fn updates(&mut self) -> Vec<ClientWsUpdate> {
        iter::from_fn(|| self.updates.try_recv().ok()).collect()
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

    /// The servers on a host, the user's own by default, that the user is in.
    /// Starts a thread in a channel from a new message.
    pub async fn create_thread(&self, channel: &ServerChannel) -> ServerThread {
        let text_channel = channel.text_channel_ref().unwrap();
        let starter = self.send(&text_channel, "Let's discuss").await;
        let new_thread = NewServerThread {
            starter_message_id: Some(starter.id),
            starter_message: None,
            title: None,
            metadata: None,
            first_message: None,
        };
        request!(
            self,
            ClientWsRequest::ThreadsCreate {
                channel_ref: channel.to_ref(),
                new_thread: Box::new(new_thread),
            },
            ClientWsReply::ThreadsCreate(created) => created.thread
        )
    }

    pub async fn joined_servers(
        &self,
        target_host: Option<Host>,
    ) -> Vec<JoinedServer> {
        request!(
            self,
            ClientWsRequest::ServersGetJoined { target_host },
            ClientWsReply::ServersGetJoined(servers) => servers
        )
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
        self.next_update(|update| match update {
            ClientWsUpdate::ServersMoved { server_refs } => Some(server_refs),
            _ => None,
        })
        .await
    }

    pub async fn send(&self, channel: &TextChannelRef, body: &str) -> Message {
        let new_message = NewMessage {
            author: self.user_ref.clone(),
            body: body.into(),
            reply_to: None,
            metadata: None,
            attachments: Vec::new(),
            idempotency_key: None,
            profile_id: None,
            displayed_created_at: None,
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

    /// Starts an upload of a file, which isn't sent yet.
    pub async fn start_upload(
        &self,
        channel: &TextChannelRef,
        size: u64,
    ) -> Result<AssetUpload, Error> {
        let new_asset = NewAsset {
            name: "Résumé.txt".into(),
            content_type: "text/plain".into(),
            size,
        };
        let reply = self
            .request(ClientWsRequest::AssetsCreate {
                text_channel_ref: channel.clone(),
                new_asset,
            })
            .await?;
        let ClientWsReply::AssetsCreate(upload) = reply else {
            panic!("unexpected reply: {reply:?}");
        };
        Ok(upload)
    }

    /// Uploads a file to a text channel.
    pub async fn upload(&self, channel: &TextChannelRef, file: &str) -> Asset {
        let upload =
            self.start_upload(channel, file.len() as u64).await.unwrap();
        put(&upload.url, file).await.unwrap();
        let asset_ref = AssetRef::new(channel.host.clone(), upload.asset.id);
        request!(
            self,
            ClientWsRequest::AssetsComplete { asset_ref },
            ClientWsReply::AssetsComplete(asset) => asset
        )
    }

    pub async fn send_attachments(
        &self,
        channel: &TextChannelRef,
        attachments: Vec<AssetId>,
    ) -> Result<Message, Error> {
        let new_message = NewMessage {
            author: self.user_ref.clone(),
            body: String::new(),
            reply_to: None,
            metadata: None,
            attachments,
            idempotency_key: None,
            profile_id: None,
            displayed_created_at: None,
        };
        let reply = self
            .request(ClientWsRequest::MessagesCreate {
                text_channel_ref: channel.clone(),
                new_message,
                mark_read: false,
            })
            .await?;
        let ClientWsReply::MessagesCreate(message) = reply else {
            panic!("unexpected reply: {reply:?}");
        };
        Ok(message)
    }

    /// Replaces a message's attachments.
    pub async fn edit_attachments(
        &self,
        message: &Message,
        attachments: Vec<AssetId>,
    ) -> Result<Message, Error> {
        let message_update = MessageUpdate {
            body: None,
            metadata: None,
            attachments: Some(attachments),
            expected_updated_at: message.updated_at,
        };
        let reply = self
            .request(ClientWsRequest::MessagesUpdate {
                message_ref: message.to_ref(),
                message_update,
            })
            .await?;
        let ClientWsReply::MessagesUpdate(message) = reply else {
            panic!("unexpected reply: {reply:?}");
        };
        Ok(message)
    }

    pub async fn update_user_limits(
        &self,
        user_ref: &UserRef,
        limits_update: UserAssetLimitsUpdate,
    ) -> Result<UserAssetLimits, Error> {
        let reply = self
            .request(ClientWsRequest::AssetsUpdateUserLimits {
                user_ref: user_ref.clone(),
                limits_update,
            })
            .await?;
        let ClientWsReply::AssetsUpdateUserLimits(limits) = reply else {
            panic!("unexpected reply: {reply:?}");
        };
        Ok(limits)
    }

    /// Changes the total size of a text channel's asset store, or removes the
    /// limit.
    pub async fn update_store_limit(
        &self,
        channel: &TextChannelRef,
        total_size: Option<u64>,
    ) -> Result<AssetStoreLimits, Error> {
        let limits_update = AssetStoreLimitsUpdate {
            total_size: Some(total_size),
        };
        let reply = self
            .request(ClientWsRequest::AssetsUpdateStoreLimits {
                text_channel_ref: channel.clone(),
                limits_update,
            })
            .await?;
        let ClientWsReply::AssetsUpdateStoreLimits(limits) = reply else {
            panic!("unexpected reply: {reply:?}");
        };
        Ok(limits)
    }

    /// Gets URLs to download assets of a host, in any order.
    pub async fn asset_urls(
        &self,
        host: &Host,
        asset_ids: Vec<AssetId>,
        download: bool,
    ) -> Result<Vec<AssetUrl>, Error> {
        let host = host.clone();
        let reply = self
            .request(ClientWsRequest::AssetsGetUrls {
                host,
                asset_ids,
                download,
            })
            .await?;
        let ClientWsReply::AssetsGetUrls(urls) = reply else {
            panic!("unexpected reply: {reply:?}");
        };
        Ok(urls)
    }

    /// Fetches a text channel's latest messages, newest first.
    pub async fn messages(&self, channel: &TextChannelRef) -> Vec<Message> {
        self.messages_with_urls(channel, false).await.0
    }

    /// Like [`Self::messages`], with the URLs of their attachments, which the
    /// host may defer if allowed to.
    pub async fn messages_with_urls(
        &self,
        channel: &TextChannelRef,
        allow_deferred_asset_urls: bool,
    ) -> (Vec<Message>, AssetUrls) {
        request!(
            self,
            ClientWsRequest::MessagesGetByTextChannel {
                text_channel_ref: channel.clone(),
                page: MessagePageQuery::default(),
                allow_deferred_asset_urls,
            },
            ClientWsReply::MessagesGetByTextChannel(page) => {
                (page.content.messages, page.urls)
            }
        )
    }

    /// Waits for the next URLs of attachments that a host sends by itself.
    pub async fn next_asset_urls(&mut self) -> AssetUrls {
        self.next_update(|update| match update {
            ClientWsUpdate::AssetUrlsUpdated { urls, .. } => Some(urls),
            _ => None,
        })
        .await
    }

    /// Waits for the next live message.
    pub async fn next_message(&mut self) -> Message {
        self.next_update(|update| match update {
            ClientWsUpdate::MessageUpserted(message) => Some(message),
            _ => None,
        })
        .await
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
        self.next_update(|update| {
            (update == ClientWsUpdate::ReadPositionsStale).then_some(())
        })
        .await
    }
}
