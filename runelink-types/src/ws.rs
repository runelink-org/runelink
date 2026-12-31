use crate::{
    channel::ServerChannelUpdate, message::MessageUpdate, server::ServerUpdate,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use time::OffsetDateTime;

use crate::{
    app::{
        AppAuthorization, AppAuthorizationPreview, AppAuthorizationRequest,
        NewAppAuthorization,
    },
    asset::{
        Asset, AssetId, AssetRef, AssetStoreLimits, AssetStoreLimitsUpdate,
        AssetUpload, AssetUrl, AssetUrls, NewAsset, UserAssetLimits,
        UserAssetLimitsUpdate, WithAssetUrls,
    },
    auth::{
        AuthTokenPasswordRequest, AuthTokenRefreshRequest, JwksResponse,
        OidcDiscoveryDocument, SignupRequest, TokenResponse,
    },
    ban::{ServerBan, ServerBanTarget},
    cached_state::{CachedState, CachedUser},
    call::{CallReply, CallRequest, ChannelCall, HostCalls},
    channel::{
        NewServerChannel, ServerChannel, ServerChannelId, ServerChannelMove,
        ServerChannelRef, TextChannelId, TextChannelOwner, TextChannelRef,
        VoiceChannelId, VoiceChannelRef,
    },
    dm_channel::{
        DmChannel, DmChannelId, DmChannelMember, DmChannelMembership,
        DmChannelMembershipUpdate, DmChannelRef, DmChannelRole,
        DmChannelUpdate, FullDmChannelMembership, NewDmChannel,
        NewDmChannelMembership,
    },
    document::{Document, DocumentUpdate},
    host::Host,
    invite::{NewServerInvite, ServerInvite, ServerInviteUpdate, Timestamp},
    login::{
        CreatedApiToken, LinkedAccountLogin, Login, LoginId, LoginSession,
        LoginSessionId, NewApiToken, NewLinkedAccount, NewPassword,
    },
    message::{
        Message, MessageId, MessagePage, MessagePageQuery, MessageRef,
        NewMessage,
    },
    presence::{
        ChannelTyping, ChosenPresenceStatus, OwnedChannelTyping,
        RelayedPresenceStatus, TypingSnapshot, UserPresenceStatus, UserTyping,
    },
    profile::{
        FullProfile, NewProfile, OwnedProfile, ProfileId, ProfileRef,
        ProfileUpdate,
    },
    read_position::{OwnedReadPosition, ReadPosition, ReadPositionSummary},
    server::{
        FullServerMembership, JoinedServer, NewServer, NewServerMembership,
        NewServerMembershipFull, Server, ServerId, ServerMember,
        ServerMembership, ServerMembershipUpdate, ServerMove, ServerPreview,
        ServerRef, ServerWithChannels,
    },
    thread::{
        CreatedServerThread, NewServerThread, ServerThread, ServerThreadId,
        ServerThreadPage, ServerThreadPageQuery, ServerThreadRef,
        ServerThreadUpdate,
    },
    user::{NewUser, User, UserAccount, UserProfile, UserRef, UserUpdate},
};

use crate::capability::{Capability, CapabilityHello, CapabilityWelcome};

pub use crate::ids::{EventId, RequestId};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct WsError {
    pub code: String,
    pub message: String,
    pub details: Option<Value>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AuthTokenAccessRequest {
    pub access_token: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientWsConnectionState {
    Unauthenticated,
    Authenticated { user_ref: UserRef },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum FederationWsConnectionState {
    Unauthenticated,
    Authenticated { host: Host },
}

/// Request enum for websocket client traffic. Variants map to existing API endpoints.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientWsRequest {
    ServersUpdate {
        server_ref: ServerRef,
        server_update: ServerUpdate,
    },
    ChannelsUpdate {
        channel_ref: ServerChannelRef,
        channel_update: ServerChannelUpdate,
    },
    MessagesUpdate {
        message_ref: MessageRef,
        message_update: MessageUpdate,
    },
    Ping,
    OidcDiscovery,
    OidcJwks,
    ConnectionState,
    AuthSignup(SignupRequest),
    AuthTokenPassword(AuthTokenPasswordRequest),
    AuthTokenRefresh(AuthTokenRefreshRequest),
    AuthTokenAccess(AuthTokenAccessRequest),
    AuthUserinfo,
    AuthRegisterClient,
    /// The user's own logins
    LoginsGetAll,
    LoginsCreateApiToken(NewApiToken),
    /// Fails if the user already has a password.
    LoginsCreatePassword(NewPassword),
    /// Deletes an API token, a connected app, or the password of a linked
    /// account, along with its sessions and connections. This connection is
    /// only logged out, so that it gets the reply.
    LoginsDelete {
        login_id: LoginId,
    },
    /// The user's own sessions
    LoginSessionsGetAll,
    /// Ends one of the user's sessions, closing its connections. This
    /// connection is only logged out, so that it gets the reply.
    LoginSessionsDelete {
        session_id: LoginSessionId,
    },
    /// The accounts that the user manages
    LinkedAccountsGetAll,
    LinkedAccountsCreate(NewLinkedAccount),
    /// Replies with tokens for the linked account. This connection stays
    /// logged in as the user.
    LinkedAccountsLogIn(LinkedAccountLogin),
    /// Checks an app's request to be connected, before the user decides.
    AppsPreviewAuthorization(AppAuthorizationRequest),
    AppsAuthorize(NewAppAuthorization),
    UsersCreate(NewUser),
    UsersGetAll,
    UsersGetByRef {
        user_ref: UserRef,
    },
    UsersUpdate {
        user_ref: UserRef,
        user_update: UserUpdate,
    },
    UsersDelete {
        user_ref: UserRef,
    },
    MembershipsGetByUser {
        user_ref: UserRef,
    },
    MembershipsGetMembersByServer {
        server_ref: ServerRef,
    },
    MembershipsGetByUserAndServer {
        server_ref: ServerRef,
        user_ref: UserRef,
    },
    MembershipsCreate {
        new_membership: NewServerMembership,
    },
    MembershipsUpdate {
        server_ref: ServerRef,
        user_ref: UserRef,
        membership_update: ServerMembershipUpdate,
    },
    /// Changes the authenticated user's server profile, which they get with
    /// the first change and lose once it is empty.
    MembershipsUpdateProfile {
        server_ref: ServerRef,
        user_ref: UserRef,
        profile_update: ProfileUpdate,
    },
    MembershipsDelete {
        server_ref: ServerRef,
        user_ref: UserRef,
    },
    ServersCreate {
        new_server: NewServer,
        target_host: Option<Host>,
    },
    ServersGetAll {
        target_host: Option<Host>,
    },
    ServersGetById {
        server_ref: ServerRef,
    },
    ServersGetWithChannels {
        server_ref: ServerRef,
    },
    /// The servers on a host, this one by default, that the authenticated
    /// user is in, in no particular order. Loads what getting each with its
    /// channels, and then its threads, would.
    ServersGetJoined {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target_host: Option<Host>,
    },
    ServersDelete {
        server_ref: ServerRef,
    },
    /// Moves a server among those the authenticated user is in.
    ServersMove {
        server_ref: ServerRef,
        server_move: ServerMove,
    },
    /// What the user may see of a server that they aren't in.
    ServersGetPreview {
        server_ref: ServerRef,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        invite_code: Option<String>,
    },
    InvitesCreate {
        server_ref: ServerRef,
        new_invite: NewServerInvite,
    },
    /// The server's invites, newest first, leaving out those that were revoked
    /// or have no uses left unless `include_spent`.
    InvitesGetByServer {
        server_ref: ServerRef,
        #[serde(default)]
        include_spent: bool,
    },
    InvitesUpdate {
        server_ref: ServerRef,
        invite_code: String,
        invite_update: ServerInviteUpdate,
    },
    InvitesRevoke {
        server_ref: ServerRef,
        invite_code: String,
    },
    /// Keep a user or host out of the server, removing those already in it.
    BansCreate {
        server_ref: ServerRef,
        target: ServerBanTarget,
    },
    BansGetByServer {
        server_ref: ServerRef,
    },
    BansDelete {
        server_ref: ServerRef,
        target: ServerBanTarget,
    },
    ChannelsCreate {
        server_ref: ServerRef,
        new_channel: NewServerChannel,
    },
    ChannelsGetAll {
        target_host: Option<Host>,
    },
    ChannelsGetByServer {
        server_ref: ServerRef,
    },
    ChannelsGetById {
        channel_ref: ServerChannelRef,
    },
    ChannelsGetDocument {
        channel_ref: ServerChannelRef,
    },
    ChannelsUpdateDocument {
        channel_ref: ServerChannelRef,
        document_update: DocumentUpdate,
    },
    ChannelsDelete {
        channel_ref: ServerChannelRef,
    },
    ChannelsMove {
        channel_ref: ServerChannelRef,
        channel_move: ServerChannelMove,
    },
    MessagesCreate {
        text_channel_ref: TextChannelRef,
        new_message: NewMessage,
        /// Also moves the author's read position to the new message, which
        /// otherwise stays where it was.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        mark_read: bool,
    },
    MessagesGetByTextChannel {
        text_channel_ref: TextChannelRef,
        #[serde(flatten)]
        page: MessagePageQuery,
        /// Only for clients that support `assets.events`. See
        /// [`AssetUrls::deferred_asset_urls`].
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_deferred_asset_urls: bool,
    },
    MessagesGetById {
        message_ref: MessageRef,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        allow_deferred_asset_urls: bool,
    },
    MessagesDelete {
        message_ref: MessageRef,
    },
    /// Creates a message profile, which only admins of its server or group DM
    /// channel can.
    ProfilesCreate {
        host: Host,
        #[serde(flatten)]
        owner: TextChannelOwner,
        new_profile: NewProfile,
    },
    /// Gets a server profile or message profile with its bio.
    ProfilesGetByRef {
        profile_ref: ProfileRef,
    },
    /// Changes a message profile, along with every message that shows it.
    ProfilesUpdate {
        profile_ref: ProfileRef,
        profile_update: ProfileUpdate,
    },
    /// Start uploading a file to the asset store of the text channel's
    /// channel.
    AssetsCreate {
        text_channel_ref: TextChannelRef,
        new_asset: NewAsset,
    },
    /// Finish an upload, once its file was sent.
    AssetsComplete {
        asset_ref: AssetRef,
    },
    /// Delete an asset of the user's that was never attached to a message.
    AssetsDelete {
        asset_ref: AssetRef,
    },
    /// Get URLs to download assets of one host. Assets that no longer exist
    /// are left out.
    AssetsGetUrls {
        host: Host,
        asset_ids: Vec<AssetId>,
    },
    // Only host admins get and change limits, of their own host
    /// Get how much a user of any host can upload to this host.
    AssetsGetUserLimits {
        user_ref: UserRef,
    },
    AssetsUpdateUserLimits {
        user_ref: UserRef,
        limits_update: UserAssetLimitsUpdate,
    },
    /// Get how much the asset store that a text channel's messages use can
    /// hold.
    AssetsGetStoreLimits {
        text_channel_ref: TextChannelRef,
    },
    AssetsUpdateStoreLimits {
        text_channel_ref: TextChannelRef,
        limits_update: AssetStoreLimitsUpdate,
    },
    /// Create a DM channel with the authenticated user on `target_host`,
    /// which defaults to their home host.
    DmChannelsCreate {
        new_dm_channel: NewDmChannel,
        target_host: Option<Host>,
    },
    DmChannelsGetById {
        dm_channel_ref: DmChannelRef,
    },
    DmChannelsUpdate {
        dm_channel_ref: DmChannelRef,
        dm_channel_update: DmChannelUpdate,
    },
    /// The DM channels a user is in, latest message first, which only they
    /// may list.
    DmMembershipsGetByUser {
        user_ref: UserRef,
    },
    DmMembershipsGetMembersByDmChannel {
        dm_channel_ref: DmChannelRef,
    },
    DmMembershipsCreate {
        new_membership: NewDmChannelMembership,
    },
    DmMembershipsUpdate {
        dm_channel_ref: DmChannelRef,
        user_ref: UserRef,
        membership_update: DmChannelMembershipUpdate,
    },
    DmMembershipsDelete {
        dm_channel_ref: DmChannelRef,
        user_ref: UserRef,
    },
    /// The authenticated user's read positions in every text channel of the
    /// servers and DM channels they are in. Channels on hosts that can't be
    /// reached are left out, and a `ReadPositionsStale` update is sent once
    /// they can be.
    ReadPositionsGetAll,
    /// The authenticated user's read position in a text channel.
    ReadPositionsGetByTextChannel {
        text_channel_ref: TextChannelRef,
    },
    /// Moves the authenticated user's read position in a message's text
    /// channel to the message, unless it is already past it, which drops the
    /// marks it passes. Replies with the position it ends up at, which leaves
    /// out the marks after it if it moved, so clients keep theirs.
    ReadPositionsSet {
        message_ref: MessageRef,
    },
    /// Marks a message read on its own for the authenticated user, unless
    /// their read position in its text channel is already past it. Replies
    /// with the position it ends up at.
    ReadPositionsMark {
        message_ref: MessageRef,
    },
    /// Starts a thread beneath a server channel, joined by the
    /// authenticated user.
    ThreadsCreate {
        channel_ref: ServerChannelRef,
        new_thread: Box<NewServerThread>,
    },
    /// The threads in a server that aren't archived, leaving out those in
    /// forums, which are listed by channel. `ThreadUpserted` is still sent for
    /// those, so clients that keep a server's threads from updates check the
    /// parent channel's kind.
    ThreadsGetByServer {
        server_ref: ServerRef,
    },
    /// A page of the threads beneath a server channel, sorted and filtered
    /// as `page` says.
    ThreadsGetByChannel {
        channel_ref: ServerChannelRef,
        #[serde(flatten)]
        page: ServerThreadPageQuery,
    },
    ThreadsGetById {
        thread_ref: ServerThreadRef,
    },
    ThreadsUpdate {
        thread_ref: ServerThreadRef,
        thread_update: ServerThreadUpdate,
    },
    /// Deletes a thread and its messages. A post's starter message goes with
    /// it, and its creator can delete it too.
    ThreadsDelete {
        thread_ref: ServerThreadRef,
    },
    /// Joins the authenticated user to a thread, starting their read
    /// position at its latest message, or at no message in a thread without
    /// any.
    ThreadsJoin {
        thread_ref: ServerThreadRef,
    },
    /// Removes the authenticated user from a thread, dropping their read
    /// position in it.
    ThreadsLeave {
        thread_ref: ServerThreadRef,
    },
    /// Chooses the authenticated user's presence status.
    PresenceStatusUpdate {
        status: ChosenPresenceStatus,
    },
    /// Replaces the text channels this connection's user is typing in. It is
    /// sent whenever they change, and every
    /// [`TYPING_HEARTBEAT_INTERVAL`](crate::presence::TYPING_HEARTBEAT_INTERVAL)
    /// while there are any, since the host forgets them after
    /// [`TYPING_TIMEOUT`](crate::presence::TYPING_TIMEOUT). The user is typing
    /// in a channel if any of their connections says so. Hosts accept it
    /// whatever status the user chose, so clients decide whether invisible
    /// users send it.
    PresenceTypingUpdate {
        text_channel_refs: Vec<TextChannelRef>,
    },
    /// The calls on a host, or on the user's home host, in the servers that
    /// the user is in. Clients ask each host once they connect, and again when
    /// they join a server, since they get a `CallUpdated` only for changes.
    CallsGetAll {
        target_host: Option<Host>,
    },
    Calls {
        voice_channel_ref: VoiceChannelRef,
        call_request: CallRequest,
    },
}

impl ClientWsRequest {
    pub fn capability(&self) -> Capability {
        match self {
            Self::Ping => Capability::Ping,
            Self::OidcDiscovery | Self::OidcJwks => Capability::AuthDiscovery,
            Self::ConnectionState => Capability::ConnectionState,
            Self::AuthSignup(_) => Capability::AuthSignup,
            Self::AuthTokenPassword(_) | Self::AuthTokenRefresh(_) => {
                Capability::AuthToken
            }
            Self::AuthTokenAccess(_) => Capability::AuthAuthenticate,
            Self::AuthUserinfo => Capability::AuthUserinfo,
            Self::AuthRegisterClient => Capability::AuthRegisterClient,
            Self::LoginsGetAll
            | Self::LoginSessionsGetAll
            | Self::LinkedAccountsGetAll
            | Self::AppsPreviewAuthorization(_) => Capability::LoginsRead,
            Self::LoginsCreateApiToken(_)
            | Self::LoginsCreatePassword(_)
            | Self::LinkedAccountsCreate(_)
            | Self::LinkedAccountsLogIn(_)
            | Self::AppsAuthorize(_)
            | Self::LoginsDelete { .. }
            | Self::LoginSessionsDelete { .. } => Capability::LoginsWrite,
            Self::UsersCreate(_) => Capability::UsersCreate,
            Self::UsersGetAll | Self::UsersGetByRef { .. } => {
                Capability::UsersRead
            }
            Self::UsersUpdate { .. } => Capability::UsersUpdate,
            Self::UsersDelete { .. } => Capability::UsersDelete,
            Self::MembershipsGetByUser { .. }
            | Self::MembershipsGetMembersByServer { .. }
            | Self::MembershipsGetByUserAndServer { .. } => {
                Capability::MembershipsRead
            }
            Self::MembershipsCreate { .. }
            | Self::MembershipsUpdate { .. }
            | Self::MembershipsUpdateProfile { .. }
            | Self::MembershipsDelete { .. } => Capability::MembershipsWrite,
            Self::ServersUpdate { .. } => Capability::ServersUpdate,
            Self::ServersCreate { .. } => Capability::ServersCreate,
            Self::ServersGetAll { .. }
            | Self::ServersGetById { .. }
            | Self::ServersGetWithChannels { .. } => Capability::ServersRead,
            Self::ServersGetJoined { .. } => Capability::ServersReadJoined,
            Self::ServersDelete { .. } => Capability::ServersDelete,
            Self::ServersMove { .. } => Capability::ServersMove,
            Self::ServersGetPreview { .. } => Capability::ServersRead,
            Self::InvitesGetByServer { .. } => Capability::ServerInvitesRead,
            Self::InvitesCreate { .. }
            | Self::InvitesUpdate { .. }
            | Self::InvitesRevoke { .. } => Capability::ServerInvitesWrite,
            Self::BansGetByServer { .. } => Capability::ServerBansRead,
            Self::BansCreate { .. } | Self::BansDelete { .. } => {
                Capability::ServerBansWrite
            }
            Self::ChannelsUpdate { .. }
            | Self::ChannelsUpdateDocument { .. } => Capability::ChannelsUpdate,
            Self::ChannelsCreate { .. } => Capability::ChannelsCreate,
            Self::ChannelsGetAll { .. }
            | Self::ChannelsGetByServer { .. }
            | Self::ChannelsGetById { .. }
            | Self::ChannelsGetDocument { .. } => Capability::ChannelsRead,
            Self::ChannelsDelete { .. } => Capability::ChannelsDelete,
            Self::ChannelsMove { .. } => Capability::ChannelsMove,
            Self::MessagesUpdate { .. } => Capability::MessagesUpdate,
            Self::MessagesCreate { .. } => Capability::MessagesCreate,
            Self::MessagesGetByTextChannel { .. }
            | Self::MessagesGetById { .. } => Capability::MessagesRead,
            Self::MessagesDelete { .. } => Capability::MessagesDelete,
            Self::ProfilesCreate { .. } | Self::ProfilesUpdate { .. } => {
                Capability::ProfilesWrite
            }
            Self::ProfilesGetByRef { .. } => Capability::ProfilesRead,
            Self::AssetsCreate { .. }
            | Self::AssetsComplete { .. }
            | Self::AssetsDelete { .. }
            | Self::AssetsUpdateUserLimits { .. }
            | Self::AssetsUpdateStoreLimits { .. } => Capability::AssetsWrite,
            Self::AssetsGetUrls { .. }
            | Self::AssetsGetUserLimits { .. }
            | Self::AssetsGetStoreLimits { .. } => Capability::AssetsRead,
            Self::DmChannelsCreate { .. } => Capability::DmChannelsCreate,
            Self::DmChannelsGetById { .. } => Capability::DmChannelsRead,
            Self::DmChannelsUpdate { .. } => Capability::DmChannelsUpdate,
            Self::DmMembershipsGetByUser { .. }
            | Self::DmMembershipsGetMembersByDmChannel { .. } => {
                Capability::DmMembershipsRead
            }
            Self::DmMembershipsCreate { .. }
            | Self::DmMembershipsUpdate { .. }
            | Self::DmMembershipsDelete { .. } => {
                Capability::DmMembershipsWrite
            }
            Self::ReadPositionsGetAll
            | Self::ReadPositionsGetByTextChannel { .. } => {
                Capability::ReadPositionsRead
            }
            Self::ReadPositionsSet { .. } | Self::ReadPositionsMark { .. } => {
                Capability::ReadPositionsWrite
            }
            Self::ThreadsCreate { .. } => Capability::ThreadsCreate,
            Self::ThreadsGetByServer { .. }
            | Self::ThreadsGetByChannel { .. }
            | Self::ThreadsGetById { .. } => Capability::ThreadsRead,
            Self::ThreadsUpdate { .. } => Capability::ThreadsUpdate,
            Self::ThreadsDelete { .. } => Capability::ThreadsDelete,
            Self::ThreadsJoin { .. } | Self::ThreadsLeave { .. } => {
                Capability::ThreadMembershipsWrite
            }
            Self::PresenceStatusUpdate { .. } => Capability::PresenceStatus,
            Self::PresenceTypingUpdate { .. } => Capability::PresenceTyping,
            Self::CallsGetAll { .. } | Self::Calls { .. } => Capability::Calls,
        }
    }

    /// Whether a reply is the kind the host sends for this request.
    pub fn expects_reply(&self, reply: &ClientWsReply) -> bool {
        use ClientWsReply as Reply;
        match self {
            Self::Ping => matches!(reply, Reply::Pong),
            Self::OidcDiscovery => matches!(reply, Reply::OidcDiscovery(_)),
            Self::OidcJwks => matches!(reply, Reply::OidcJwks(_)),
            Self::ConnectionState => matches!(reply, Reply::ConnectionState(_)),
            Self::AuthSignup(_) => matches!(reply, Reply::AuthSignup(_)),
            Self::AuthTokenPassword(_) | Self::AuthTokenRefresh(_) => {
                matches!(reply, Reply::AuthToken(_))
            }
            Self::AuthTokenAccess(_) => {
                matches!(reply, Reply::AuthTokenAccess(_))
            }
            // These have no replies yet
            Self::AuthUserinfo | Self::AuthRegisterClient => false,
            Self::LoginsGetAll => matches!(reply, Reply::LoginsGetAll(_)),
            Self::LoginsCreateApiToken(_) => {
                matches!(reply, Reply::LoginsCreateApiToken(_))
            }
            Self::LoginsCreatePassword(_) => {
                matches!(reply, Reply::LoginsCreatePassword(_))
            }
            Self::LoginsDelete { .. } => matches!(reply, Reply::LoginsDelete),
            Self::LoginSessionsGetAll => {
                matches!(reply, Reply::LoginSessionsGetAll(_))
            }
            Self::LoginSessionsDelete { .. } => {
                matches!(reply, Reply::LoginSessionsDelete)
            }
            Self::LinkedAccountsGetAll => {
                matches!(reply, Reply::LinkedAccountsGetAll(_))
            }
            Self::LinkedAccountsCreate(_) => {
                matches!(reply, Reply::LinkedAccountsCreate(_))
            }
            Self::LinkedAccountsLogIn(_) => {
                matches!(reply, Reply::LinkedAccountsLogIn(_))
            }
            Self::AppsPreviewAuthorization(_) => {
                matches!(reply, Reply::AppsPreviewAuthorization(_))
            }
            Self::AppsAuthorize(_) => matches!(reply, Reply::AppsAuthorize(_)),
            Self::UsersCreate(_) => matches!(reply, Reply::UsersCreate(_)),
            Self::UsersGetAll => matches!(reply, Reply::UsersGetAll(_)),
            Self::UsersGetByRef { .. } => {
                matches!(reply, Reply::UsersGetByRef(_))
            }
            Self::UsersUpdate { .. } => matches!(reply, Reply::UsersUpdate(_)),
            Self::UsersDelete { .. } => matches!(reply, Reply::UsersDelete),
            Self::MembershipsGetByUser { .. } => {
                matches!(reply, Reply::MembershipsGetByUser(_))
            }
            Self::MembershipsGetMembersByServer { .. } => {
                matches!(reply, Reply::MembershipsGetMembersByServer(_))
            }
            Self::MembershipsGetByUserAndServer { .. } => {
                matches!(reply, Reply::MembershipsGetByUserAndServer(_))
            }
            Self::MembershipsCreate { .. } => {
                matches!(reply, Reply::MembershipsCreate(_))
            }
            Self::MembershipsUpdate { .. } => {
                matches!(reply, Reply::MembershipsUpdate(_))
            }
            Self::MembershipsUpdateProfile { .. } => {
                matches!(reply, Reply::MembershipsUpdateProfile(_))
            }
            Self::MembershipsDelete { .. } => {
                matches!(reply, Reply::MembershipsDelete)
            }
            Self::ServersUpdate { .. } => {
                matches!(reply, Reply::ServersUpdate(_))
            }
            Self::ServersCreate { .. } => {
                matches!(reply, Reply::ServersCreate(_))
            }
            Self::ServersGetAll { .. } => {
                matches!(reply, Reply::ServersGetAll(_))
            }
            Self::ServersGetById { .. } => {
                matches!(reply, Reply::ServersGetById(_))
            }
            Self::ServersGetWithChannels { .. } => {
                matches!(reply, Reply::ServersGetWithChannels(_))
            }
            Self::ServersGetJoined { .. } => {
                matches!(reply, Reply::ServersGetJoined(_))
            }
            Self::ServersDelete { .. } => matches!(reply, Reply::ServersDelete),
            Self::ServersMove { .. } => matches!(reply, Reply::ServersMove(_)),
            Self::ServersGetPreview { .. } => {
                matches!(reply, Reply::ServersGetPreview(_))
            }
            Self::InvitesCreate { .. } => {
                matches!(reply, Reply::InvitesCreate(_))
            }
            Self::InvitesGetByServer { .. } => {
                matches!(reply, Reply::InvitesGetByServer(_))
            }
            Self::InvitesUpdate { .. } => {
                matches!(reply, Reply::InvitesUpdate(_))
            }
            Self::InvitesRevoke { .. } => {
                matches!(reply, Reply::InvitesRevoke(_))
            }
            Self::BansCreate { .. } => matches!(reply, Reply::BansCreate(_)),
            Self::BansGetByServer { .. } => {
                matches!(reply, Reply::BansGetByServer(_))
            }
            Self::BansDelete { .. } => matches!(reply, Reply::BansDelete),
            Self::ChannelsUpdate { .. } => {
                matches!(reply, Reply::ChannelsUpdate(_))
            }
            Self::ChannelsCreate { .. } => {
                matches!(reply, Reply::ChannelsCreate(_))
            }
            Self::ChannelsGetAll { .. } => {
                matches!(reply, Reply::ChannelsGetAll(_))
            }
            Self::ChannelsGetByServer { .. } => {
                matches!(reply, Reply::ChannelsGetByServer(_))
            }
            Self::ChannelsGetById { .. } => {
                matches!(reply, Reply::ChannelsGetById(_))
            }
            Self::ChannelsGetDocument { .. } => {
                matches!(reply, Reply::ChannelsGetDocument(_))
            }
            Self::ChannelsUpdateDocument { .. } => {
                matches!(reply, Reply::ChannelsUpdateDocument(_))
            }
            Self::ChannelsDelete { .. } => {
                matches!(reply, Reply::ChannelsDelete)
            }
            Self::ChannelsMove { .. } => {
                matches!(reply, Reply::ChannelsMove(_))
            }
            Self::MessagesUpdate { .. } => {
                matches!(reply, Reply::MessagesUpdate(_))
            }
            Self::MessagesCreate { .. } => {
                matches!(reply, Reply::MessagesCreate(_))
            }
            Self::MessagesGetByTextChannel { .. } => {
                matches!(reply, Reply::MessagesGetByTextChannel(_))
            }
            Self::MessagesGetById { .. } => {
                matches!(reply, Reply::MessagesGetById(_))
            }
            Self::MessagesDelete { .. } => {
                matches!(reply, Reply::MessagesDelete(_))
            }
            Self::ProfilesCreate { .. } => {
                matches!(reply, Reply::ProfilesCreate(_))
            }
            Self::ProfilesGetByRef { .. } => {
                matches!(reply, Reply::ProfilesGetByRef(_))
            }
            Self::ProfilesUpdate { .. } => {
                matches!(reply, Reply::ProfilesUpdate(_))
            }
            Self::AssetsCreate { .. } => {
                matches!(reply, Reply::AssetsCreate(_))
            }
            Self::AssetsComplete { .. } => {
                matches!(reply, Reply::AssetsComplete(_))
            }
            Self::AssetsDelete { .. } => {
                matches!(reply, Reply::AssetsDelete)
            }
            Self::AssetsGetUrls { .. } => {
                matches!(reply, Reply::AssetsGetUrls(_))
            }
            Self::AssetsGetUserLimits { .. } => {
                matches!(reply, Reply::AssetsGetUserLimits(_))
            }
            Self::AssetsUpdateUserLimits { .. } => {
                matches!(reply, Reply::AssetsUpdateUserLimits(_))
            }
            Self::AssetsGetStoreLimits { .. } => {
                matches!(reply, Reply::AssetsGetStoreLimits(_))
            }
            Self::AssetsUpdateStoreLimits { .. } => {
                matches!(reply, Reply::AssetsUpdateStoreLimits(_))
            }
            Self::DmChannelsCreate { .. } => {
                matches!(reply, Reply::DmChannelsCreate(_))
            }
            Self::DmChannelsGetById { .. } => {
                matches!(reply, Reply::DmChannelsGetById(_))
            }
            Self::DmChannelsUpdate { .. } => {
                matches!(reply, Reply::DmChannelsUpdate(_))
            }
            Self::DmMembershipsGetByUser { .. } => {
                matches!(reply, Reply::DmMembershipsGetByUser(_))
            }
            Self::DmMembershipsGetMembersByDmChannel { .. } => {
                matches!(reply, Reply::DmMembershipsGetMembersByDmChannel(_))
            }
            Self::DmMembershipsCreate { .. } => {
                matches!(reply, Reply::DmMembershipsCreate(_))
            }
            Self::DmMembershipsUpdate { .. } => {
                matches!(reply, Reply::DmMembershipsUpdate(_))
            }
            Self::DmMembershipsDelete { .. } => {
                matches!(reply, Reply::DmMembershipsDelete)
            }
            Self::ReadPositionsGetAll => {
                matches!(reply, Reply::ReadPositionsGetAll(_))
            }
            Self::ReadPositionsGetByTextChannel { .. } => {
                matches!(reply, Reply::ReadPositionsGetByTextChannel(_))
            }
            Self::ReadPositionsSet { .. } => {
                matches!(reply, Reply::ReadPositionsSet(_))
            }
            Self::ReadPositionsMark { .. } => {
                matches!(reply, Reply::ReadPositionsMark(_))
            }
            Self::ThreadsCreate { .. } => {
                matches!(reply, Reply::ThreadsCreate(_))
            }
            Self::ThreadsGetByServer { .. } => {
                matches!(reply, Reply::ThreadsGetByServer(_))
            }
            Self::ThreadsGetByChannel { .. } => {
                matches!(reply, Reply::ThreadsGetByChannel(_))
            }
            Self::ThreadsGetById { .. } => {
                matches!(reply, Reply::ThreadsGetById(_))
            }
            Self::ThreadsUpdate { .. } => {
                matches!(reply, Reply::ThreadsUpdate(_))
            }
            Self::ThreadsDelete { .. } => matches!(reply, Reply::ThreadsDelete),
            Self::ThreadsJoin { .. } => matches!(reply, Reply::ThreadsJoin),
            Self::ThreadsLeave { .. } => matches!(reply, Reply::ThreadsLeave),
            Self::PresenceStatusUpdate { .. } => {
                matches!(reply, Reply::PresenceStatusUpdate)
            }
            Self::PresenceTypingUpdate { .. } => {
                matches!(reply, Reply::PresenceTypingUpdate)
            }
            Self::CallsGetAll { .. } => {
                matches!(reply, Reply::CallsGetAll(_))
            }
            Self::Calls { .. } => matches!(reply, Reply::Calls(_)),
        }
    }
}

/// Reply enum for websocket client traffic. Variants map 1:1 with request outcomes.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientWsReply {
    ServersUpdate(Server),
    ChannelsUpdate(ServerChannel),
    MessagesUpdate(Message),
    Pong,
    OidcDiscovery(OidcDiscoveryDocument),
    OidcJwks(JwksResponse),
    ConnectionState(ClientWsConnectionState),
    AuthSignup(User),
    AuthToken(TokenResponse),
    AuthTokenAccess(ClientWsConnectionState),
    LoginsGetAll(Vec<Login>),
    LoginsCreateApiToken(CreatedApiToken),
    LoginsCreatePassword(Login),
    LoginsDelete,
    LoginSessionsGetAll(Vec<LoginSession>),
    LoginSessionsDelete,
    LinkedAccountsGetAll(Vec<User>),
    LinkedAccountsCreate(User),
    LinkedAccountsLogIn(TokenResponse),
    AppsPreviewAuthorization(AppAuthorizationPreview),
    AppsAuthorize(AppAuthorization),
    UsersCreate(User),
    UsersGetAll(Vec<User>),
    UsersGetByRef(UserProfile),
    UsersUpdate(UserProfile),
    UsersDelete,
    MembershipsGetByUser(Vec<ServerMembership>),
    MembershipsGetMembersByServer(Vec<ServerMember>),
    MembershipsGetByUserAndServer(ServerMember),
    MembershipsCreate(FullServerMembership),
    MembershipsUpdate(FullServerMembership),
    MembershipsUpdateProfile(FullServerMembership),
    MembershipsDelete,
    ServersCreate(Server),
    ServersGetAll(Vec<ServerPreview>),
    ServersGetById(Server),
    ServersGetWithChannels(ServerWithChannels),
    ServersGetJoined(Vec<JoinedServer>),
    ServersDelete,
    /// The servers the user is in, in their new order.
    ServersMove(Vec<ServerRef>),
    ServersGetPreview(ServerPreview),
    InvitesCreate(ServerInvite),
    InvitesGetByServer(Vec<ServerInvite>),
    InvitesUpdate(ServerInvite),
    InvitesRevoke(ServerInvite),
    BansCreate(ServerBan),
    BansGetByServer(Vec<ServerBan>),
    BansDelete,
    ChannelsCreate(ServerChannel),
    ChannelsGetAll(Vec<ServerChannel>),
    ChannelsGetByServer(Vec<ServerChannel>),
    ChannelsGetById(ServerChannel),
    ChannelsGetDocument(Document),
    ChannelsUpdateDocument(Document),
    ChannelsDelete,
    ChannelsMove(Vec<ServerChannel>),
    MessagesCreate(Message),
    MessagesGetByTextChannel(WithAssetUrls<MessagePage>),
    MessagesGetById(WithAssetUrls<Message>),
    MessagesDelete(Message),
    ProfilesCreate(FullProfile),
    ProfilesGetByRef(FullProfile),
    ProfilesUpdate(FullProfile),
    AssetsCreate(AssetUpload),
    AssetsComplete(Asset),
    AssetsDelete,
    AssetsGetUrls(Vec<AssetUrl>),
    AssetsGetUserLimits(UserAssetLimits),
    AssetsUpdateUserLimits(UserAssetLimits),
    AssetsGetStoreLimits(AssetStoreLimits),
    AssetsUpdateStoreLimits(AssetStoreLimits),
    DmChannelsCreate(DmChannel),
    DmChannelsGetById(DmChannel),
    DmChannelsUpdate(DmChannel),
    DmMembershipsGetByUser(Vec<DmChannelMembership>),
    DmMembershipsGetMembersByDmChannel(Vec<DmChannelMember>),
    DmMembershipsCreate(FullDmChannelMembership),
    DmMembershipsUpdate(FullDmChannelMembership),
    DmMembershipsDelete,
    ReadPositionsGetAll(Vec<ReadPositionSummary>),
    ReadPositionsGetByTextChannel(ReadPositionSummary),
    ReadPositionsSet(ReadPosition),
    ReadPositionsMark(ReadPosition),
    ThreadsCreate(Box<CreatedServerThread>),
    ThreadsGetByServer(Vec<ServerThread>),
    ThreadsGetByChannel(ServerThreadPage),
    ThreadsGetById(ServerThread),
    ThreadsUpdate(ServerThread),
    ThreadsDelete,
    ThreadsJoin,
    ThreadsLeave,
    PresenceStatusUpdate,
    PresenceTypingUpdate,
    CallsGetAll(HostCalls),
    Calls(CallReply),
}

/// Request enum for federation websocket traffic.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum FederationWsRequest {
    ServersUpdate {
        server_id: ServerId,
        server_update: ServerUpdate,
    },
    ChannelsUpdate {
        channel_id: ServerChannelId,
        channel_update: ServerChannelUpdate,
    },
    MessagesUpdate {
        message_id: MessageId,
        message_update: MessageUpdate,
    },
    ConnectionState,
    UsersGetByRef {
        user_ref: UserRef,
    },
    MembershipsCreate {
        new_membership: NewServerMembershipFull,
    },
    MembershipsUpdate {
        server_id: ServerId,
        user_ref: UserRef,
        membership_update: ServerMembershipUpdate,
    },
    MembershipsUpdateProfile {
        server_id: ServerId,
        user_ref: UserRef,
        profile_update: ProfileUpdate,
    },
    MembershipsDelete {
        server_id: ServerId,
        user_ref: UserRef,
    },
    MembershipsGetMembersByServer {
        server_id: ServerId,
    },
    MembershipsGetByUserAndServer {
        server_id: ServerId,
        user_ref: UserRef,
    },
    ServersCreate(NewServer),
    ServersDelete {
        server_id: ServerId,
    },
    /// What the delegated user may see of a server that they aren't in.
    ServersGetPreview {
        server_id: ServerId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        invite_code: Option<String>,
    },
    InvitesCreate {
        server_id: ServerId,
        new_invite: NewServerInvite,
    },
    /// The server's invites, newest first, leaving out those that were revoked
    /// or have no uses left unless `include_spent`.
    InvitesGetByServer {
        server_id: ServerId,
        #[serde(default)]
        include_spent: bool,
    },
    InvitesUpdate {
        server_id: ServerId,
        invite_code: String,
        invite_update: ServerInviteUpdate,
    },
    InvitesRevoke {
        server_id: ServerId,
        invite_code: String,
    },
    /// Keep a user or host out of the server, removing those already in it.
    BansCreate {
        server_id: ServerId,
        target: ServerBanTarget,
    },
    BansGetByServer {
        server_id: ServerId,
    },
    BansDelete {
        server_id: ServerId,
        target: ServerBanTarget,
    },
    ServersGetAll,
    ServersGetById {
        server_id: ServerId,
    },
    ServersGetWithChannels {
        server_id: ServerId,
    },
    /// The servers here that the delegated user is in.
    ServersGetJoined,
    ChannelsCreate {
        server_id: ServerId,
        new_channel: NewServerChannel,
    },
    ChannelsGetAll,
    ChannelsGetByServer {
        server_id: ServerId,
    },
    ChannelsGetById {
        channel_id: ServerChannelId,
    },
    ChannelsGetDocument {
        channel_id: ServerChannelId,
    },
    ChannelsUpdateDocument {
        channel_id: ServerChannelId,
        document_update: DocumentUpdate,
    },
    ChannelsDelete {
        channel_id: ServerChannelId,
    },
    ChannelsMove {
        channel_id: ServerChannelId,
        channel_move: ServerChannelMove,
    },
    MessagesCreate {
        text_channel_id: TextChannelId,
        new_message: NewMessage,
    },
    MessagesGetByTextChannel {
        text_channel_id: TextChannelId,
        #[serde(flatten)]
        page: MessagePageQuery,
    },
    MessagesGetById {
        message_id: MessageId,
    },
    MessagesDelete {
        message_id: MessageId,
    },
    ProfilesCreate {
        #[serde(flatten)]
        owner: TextChannelOwner,
        new_profile: NewProfile,
    },
    ProfilesGetById {
        profile_id: ProfileId,
    },
    ProfilesUpdate {
        profile_id: ProfileId,
        profile_update: ProfileUpdate,
    },
    AssetsCreate {
        text_channel_id: TextChannelId,
        new_asset: NewAsset,
    },
    AssetsComplete {
        asset_id: AssetId,
    },
    AssetsDelete {
        asset_id: AssetId,
    },
    AssetsGetUrls {
        asset_ids: Vec<AssetId>,
    },
    /// Create a DM channel on this host with the delegated user.
    DmChannelsCreate(NewDmChannel),
    DmChannelsGetById {
        dm_channel_id: DmChannelId,
    },
    DmChannelsUpdate {
        dm_channel_id: DmChannelId,
        dm_channel_update: DmChannelUpdate,
    },
    DmMembershipsGetMembersByDmChannel {
        dm_channel_id: DmChannelId,
    },
    DmMembershipsCreate {
        dm_channel_id: DmChannelId,
        user_ref: UserRef,
        role: DmChannelRole,
    },
    DmMembershipsUpdate {
        dm_channel_id: DmChannelId,
        user_ref: UserRef,
        membership_update: DmChannelMembershipUpdate,
    },
    DmMembershipsDelete {
        dm_channel_id: DmChannelId,
        user_ref: UserRef,
    },
    /// Memberships of the receiving host's users in a DM channel on the
    /// sending host, for it to keep before the DM channel's host announces
    /// them. Its reply confirms that it did.
    DmMembershipsCache(Vec<DmChannelMembership>),
    /// The delegated user's read position at a message on this host, with
    /// what owns its text channel.
    ReadPositionsLocate {
        message_id: MessageId,
    },
    /// Summaries of the delegated user's read positions, which their home
    /// host gives, in the text channels of this host's servers and DM
    /// channels that they are in, or only in `text_channel_id`.
    ReadPositionsGetSummaries {
        read_positions: Vec<ReadPosition>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        text_channel_id: Option<TextChannelId>,
    },
    /// The latest message up to `before` in each text channel of this host's
    /// servers and DM channels that the delegated user is in, as read
    /// positions, which their home host asks for once to start the positions
    /// of users who joined before it kept them.
    ReadPositionsGetLatest {
        #[serde(with = "time::serde::rfc3339")]
        before: OffsetDateTime,
    },
    /// Starts a thread beneath a server channel on this host, by the
    /// delegated user.
    ThreadsCreate {
        channel_id: ServerChannelId,
        new_thread: Box<NewServerThread>,
    },
    ThreadsGetByServer {
        server_id: ServerId,
    },
    /// A page of the threads beneath a server channel on this host. A page
    /// filtered by whether the delegated user joined its threads, or with
    /// their unread ones first, gives their read positions in the channel and
    /// its threads, which their home host keeps.
    ThreadsGetByChannel {
        channel_id: ServerChannelId,
        #[serde(flatten)]
        page: ServerThreadPageQuery,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        read_positions: Option<Vec<ReadPosition>>,
    },
    ThreadsGetById {
        thread_id: ServerThreadId,
    },
    ThreadsUpdate {
        thread_id: ServerThreadId,
        thread_update: ServerThreadUpdate,
    },
    ThreadsDelete {
        thread_id: ServerThreadId,
    },
    /// The presence statuses of the users who share a server or DM channel
    /// on this host with the delegated user, leaving out offline users, or of
    /// those who share one of the given servers or DM channels, including
    /// offline users. Either list given alone leaves out the other kind.
    PresenceStatusesGet {
        server_ids: Option<Vec<ServerId>>,
        /// Hosts that don't know DM channels ignore it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dm_channel_ids: Option<Vec<DmChannelId>>,
    },
    /// What this host knows about typing that the requesting host should,
    /// which replaces what the requesting host heard from it before. Hosts
    /// send it whenever they connect, or one of their connections closes,
    /// since typing may have changed or been lost meanwhile.
    PresenceTypingGet,
    CallsGetAll,
    Calls {
        voice_channel_id: VoiceChannelId,
        call_request: CallRequest,
    },
}

impl FederationWsRequest {
    pub fn capability(&self) -> Capability {
        match self {
            Self::ConnectionState => Capability::ConnectionState,
            Self::UsersGetByRef { .. } => Capability::UsersRead,
            Self::MembershipsGetMembersByServer { .. }
            | Self::MembershipsGetByUserAndServer { .. } => {
                Capability::MembershipsRead
            }
            Self::MembershipsCreate { .. }
            | Self::MembershipsUpdate { .. }
            | Self::MembershipsUpdateProfile { .. }
            | Self::MembershipsDelete { .. } => Capability::MembershipsWrite,
            Self::ServersUpdate { .. } => Capability::ServersUpdate,
            Self::ServersCreate(_) => Capability::ServersCreate,
            Self::ServersGetAll
            | Self::ServersGetById { .. }
            | Self::ServersGetWithChannels { .. } => Capability::ServersRead,
            Self::ServersGetJoined => Capability::ServersReadJoined,
            Self::ServersDelete { .. } => Capability::ServersDelete,
            Self::ServersGetPreview { .. } => Capability::ServersRead,
            Self::InvitesGetByServer { .. } => Capability::ServerInvitesRead,
            Self::InvitesCreate { .. }
            | Self::InvitesUpdate { .. }
            | Self::InvitesRevoke { .. } => Capability::ServerInvitesWrite,
            Self::BansGetByServer { .. } => Capability::ServerBansRead,
            Self::BansCreate { .. } | Self::BansDelete { .. } => {
                Capability::ServerBansWrite
            }
            Self::ChannelsUpdate { .. }
            | Self::ChannelsUpdateDocument { .. } => Capability::ChannelsUpdate,
            Self::ChannelsCreate { .. } => Capability::ChannelsCreate,
            Self::ChannelsGetAll
            | Self::ChannelsGetByServer { .. }
            | Self::ChannelsGetById { .. }
            | Self::ChannelsGetDocument { .. } => Capability::ChannelsRead,
            Self::ChannelsDelete { .. } => Capability::ChannelsDelete,
            Self::ChannelsMove { .. } => Capability::ChannelsMove,
            Self::MessagesUpdate { .. } => Capability::MessagesUpdate,
            Self::MessagesCreate { .. } => Capability::MessagesCreate,
            Self::MessagesGetByTextChannel { .. }
            | Self::MessagesGetById { .. } => Capability::MessagesRead,
            Self::MessagesDelete { .. } => Capability::MessagesDelete,
            Self::ProfilesCreate { .. } | Self::ProfilesUpdate { .. } => {
                Capability::ProfilesWrite
            }
            Self::ProfilesGetById { .. } => Capability::ProfilesRead,
            Self::AssetsCreate { .. }
            | Self::AssetsComplete { .. }
            | Self::AssetsDelete { .. } => Capability::AssetsWrite,
            Self::AssetsGetUrls { .. } => Capability::AssetsRead,
            Self::DmChannelsCreate(_) => Capability::DmChannelsCreate,
            Self::DmChannelsGetById { .. } => Capability::DmChannelsRead,
            Self::DmChannelsUpdate { .. } => Capability::DmChannelsUpdate,
            Self::DmMembershipsGetMembersByDmChannel { .. } => {
                Capability::DmMembershipsRead
            }
            Self::DmMembershipsCreate { .. }
            | Self::DmMembershipsUpdate { .. }
            | Self::DmMembershipsDelete { .. }
            | Self::DmMembershipsCache(_) => Capability::DmMembershipsWrite,
            Self::ReadPositionsLocate { .. }
            | Self::ReadPositionsGetSummaries { .. }
            | Self::ReadPositionsGetLatest { .. } => {
                Capability::ReadPositionsRead
            }
            Self::ThreadsCreate { .. } => Capability::ThreadsCreate,
            Self::ThreadsGetByServer { .. }
            | Self::ThreadsGetByChannel { .. }
            | Self::ThreadsGetById { .. } => Capability::ThreadsRead,
            Self::ThreadsUpdate { .. } => Capability::ThreadsUpdate,
            Self::ThreadsDelete { .. } => Capability::ThreadsDelete,
            Self::PresenceStatusesGet { .. } => Capability::PresenceStatus,
            Self::PresenceTypingGet => Capability::PresenceTyping,
            Self::CallsGetAll | Self::Calls { .. } => Capability::Calls,
        }
    }
}

/// Reply enum for federation websocket traffic. Variants map 1:1 with request outcomes.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum FederationWsReply {
    ServersUpdate(Server),
    ChannelsUpdate(ServerChannel),
    MessagesUpdate(Message),
    ConnectionState(FederationWsConnectionState),
    UsersGetByRef(UserProfile),
    MembershipsCreate(FullServerMembership),
    MembershipsUpdate(FullServerMembership),
    MembershipsUpdateProfile(FullServerMembership),
    MembershipsDelete,
    MembershipsGetMembersByServer(Vec<ServerMember>),
    MembershipsGetByUserAndServer(ServerMember),
    ServersCreate(Server),
    ServersDelete,
    ServersGetPreview(ServerPreview),
    InvitesCreate(ServerInvite),
    InvitesGetByServer(Vec<ServerInvite>),
    InvitesUpdate(ServerInvite),
    InvitesRevoke(ServerInvite),
    BansCreate(ServerBan),
    BansGetByServer(Vec<ServerBan>),
    BansDelete,
    ServersGetAll(Vec<ServerPreview>),
    ServersGetById(Server),
    ServersGetWithChannels(ServerWithChannels),
    ServersGetJoined(Vec<JoinedServer>),
    ChannelsCreate(ServerChannel),
    ChannelsGetAll(Vec<ServerChannel>),
    ChannelsGetByServer(Vec<ServerChannel>),
    ChannelsGetById(ServerChannel),
    ChannelsGetDocument(Document),
    ChannelsUpdateDocument(Document),
    ChannelsDelete,
    ChannelsMove(Vec<ServerChannel>),
    MessagesCreate(Message),
    MessagesGetByTextChannel(MessagePage),
    MessagesGetById(Message),
    MessagesDelete(Message),
    ProfilesCreate(FullProfile),
    ProfilesGetById(FullProfile),
    ProfilesUpdate(FullProfile),
    AssetsCreate(AssetUpload),
    AssetsComplete(Asset),
    AssetsDelete,
    AssetsGetUrls(Vec<AssetUrl>),
    DmChannelsCreate(DmChannel),
    DmChannelsGetById(DmChannel),
    DmChannelsUpdate(DmChannel),
    DmMembershipsGetMembersByDmChannel(Vec<DmChannelMember>),
    DmMembershipsCreate(FullDmChannelMembership),
    DmMembershipsUpdate(FullDmChannelMembership),
    DmMembershipsDelete,
    DmMembershipsCache,
    ReadPositionsLocate(OwnedReadPosition),
    ReadPositionsGetSummaries(Vec<ReadPositionSummary>),
    ReadPositionsGetLatest(Vec<OwnedReadPosition>),
    ThreadsCreate(Box<CreatedServerThread>),
    ThreadsGetByServer(Vec<ServerThread>),
    ThreadsGetByChannel(ServerThreadPage),
    ThreadsGetById(ServerThread),
    ThreadsUpdate(ServerThread),
    ThreadsDelete,
    PresenceStatusesGet(Vec<UserPresenceStatus>),
    PresenceTypingGet(TypingSnapshot),
    CallsGetAll(HostCalls),
    Calls(CallReply),
}

impl FederationWsReply {
    /// Whether every resource in the reply that has an owning host is owned
    /// by `host`, which is what a host may reply with about its own
    /// resources. Users and members may be other hosts' users.
    pub fn is_owned_by(&self, host: &Host) -> bool {
        let channels = |channels: &[ServerChannel]| {
            channels.iter().all(|c| c.host == *host)
        };
        let messages =
            |messages: &[Message]| messages.iter().all(|m| m.host == *host);
        let threads =
            |threads: &[ServerThread]| threads.iter().all(|t| t.host == *host);
        match self {
            Self::ServersCreate(server)
            | Self::ServersGetById(server)
            | Self::ServersUpdate(server) => server.host == *host,
            Self::ServersGetAll(list) => {
                list.iter().all(|server| server.host == *host)
            }
            Self::ServersGetPreview(server) => server.host == *host,
            Self::ServersGetWithChannels(ServerWithChannels {
                server,
                channels: list,
            }) => server.host == *host && channels(list),
            Self::ServersGetJoined(joined) => joined.iter().all(|joined| {
                joined.server.host == *host
                    && channels(&joined.channels)
                    && threads(&joined.threads)
            }),
            Self::MembershipsCreate(membership)
            | Self::MembershipsUpdate(membership)
            | Self::MembershipsUpdateProfile(membership) => {
                membership.server.host == *host
            }
            Self::ChannelsCreate(channel)
            | Self::ChannelsGetById(channel)
            | Self::ChannelsUpdate(channel) => channel.host == *host,
            Self::ChannelsGetAll(list)
            | Self::ChannelsGetByServer(list)
            | Self::ChannelsMove(list) => channels(list),
            Self::MessagesCreate(message)
            | Self::MessagesGetById(message)
            | Self::MessagesUpdate(message)
            | Self::MessagesDelete(message) => message.host == *host,
            Self::MessagesGetByTextChannel(page) => messages(&page.messages),
            Self::DmChannelsCreate(dm_channel)
            | Self::DmChannelsGetById(dm_channel)
            | Self::DmChannelsUpdate(dm_channel) => dm_channel.host == *host,
            Self::DmMembershipsCreate(membership)
            | Self::DmMembershipsUpdate(membership) => {
                membership.dm_channel.host == *host
            }
            Self::ReadPositionsLocate(owned) => {
                owned.read_position.text_channel_ref.host == *host
            }
            Self::ReadPositionsGetSummaries(summaries) => summaries
                .iter()
                .all(|summary| summary.text_channel_ref.host == *host),
            Self::ReadPositionsGetLatest(positions) => {
                positions.iter().all(|owned| {
                    owned.read_position.text_channel_ref.host == *host
                })
            }
            Self::ThreadsCreate(created) => {
                let CreatedServerThread {
                    thread,
                    starter_message,
                    first_message,
                } = &**created;
                thread.host == *host
                    && starter_message.as_ref().is_none_or(|message| {
                        message.host == *host
                            && Some(message.id) == thread.starter_message_id
                    })
                    && first_message.as_ref().is_none_or(|message| {
                        message.host == *host
                            && message.text_channel_id == thread.text_channel_id
                    })
            }
            Self::ThreadsGetById(thread) | Self::ThreadsUpdate(thread) => {
                thread.host == *host
            }
            Self::ThreadsGetByServer(list) => threads(list),
            Self::ThreadsGetByChannel(page) => threads(&page.threads),
            // Peers answer for their own users only.
            Self::UsersGetByRef(profile) => profile.user.host == *host,
            // Peers answer for their own users and channels.
            Self::PresenceTypingGet(TypingSnapshot { users, channels }) => {
                users.iter().all(|typing| typing.user_ref.host == *host)
                    && channels.iter().all(|channel| {
                        channel.typing.text_channel_ref.host == *host
                    })
            }
            Self::CallsGetAll(HostCalls { calls, .. }) => calls
                .iter()
                .all(|call| call.voice_channel_ref.host == *host),
            Self::Calls(CallReply::Joined { call, .. }) => {
                call.voice_channel_ref.host == *host
            }
            // Peers answer for the members of their own servers.
            Self::PresenceStatusesGet(_)
            | Self::ConnectionState(_)
            | Self::ProfilesCreate(_)
            | Self::ProfilesGetById(_)
            | Self::ProfilesUpdate(_)
            | Self::AssetsCreate(_)
            | Self::AssetsComplete(_)
            | Self::AssetsDelete
            | Self::AssetsGetUrls(_)
            | Self::MembershipsDelete
            | Self::MembershipsGetMembersByServer(_)
            | Self::MembershipsGetByUserAndServer(_)
            | Self::ServersDelete
            | Self::InvitesCreate(_)
            | Self::InvitesGetByServer(_)
            | Self::InvitesUpdate(_)
            | Self::InvitesRevoke(_)
            | Self::BansCreate(_)
            | Self::BansGetByServer(_)
            | Self::BansDelete
            | Self::ChannelsDelete
            | Self::ChannelsGetDocument(_)
            | Self::ChannelsUpdateDocument(_)
            | Self::DmMembershipsGetMembersByDmChannel(_)
            | Self::DmMembershipsDelete
            | Self::DmMembershipsCache
            | Self::ThreadsDelete
            | Self::Calls(_) => true,
        }
    }
}

/// Client websocket updates are push-only events and do not map 1:1 with requests.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientWsUpdate {
    /// URLs of attachments on a host. They are sent with each new and edited
    /// message, which may arrive before or after them, and once those that a
    /// reply or an earlier update promised are signed.
    AssetUrlsUpdated {
        host: Host,
        #[serde(flatten)]
        urls: AssetUrls,
    },
    UserUpserted(User),
    UserDeleted {
        user_ref: UserRef,
    },
    MembershipUpserted(FullServerMembership),
    MembershipDeleted {
        server_ref: ServerRef,
        user_ref: UserRef,
    },
    ServerUpserted(Server),
    ServerDeleted {
        server_ref: ServerRef,
    },
    /// The servers the authenticated user is in, in the order they moved them
    /// to. Any others come after these, in the order they joined them.
    ServersMoved {
        server_refs: Vec<ServerRef>,
    },
    ChannelUpserted(ServerChannel),
    /// The channel's threads and the read positions in them were deleted
    /// too.
    ChannelDeleted {
        server_ref: ServerRef,
        channel_id: ServerChannelId,
    },
    MessageUpserted(Message),
    /// A message profile that messages link to was changed. Server profiles
    /// change with `MembershipUpserted` instead.
    ProfileUpserted(OwnedProfile),
    DmChannelUpserted(DmChannel),
    DmChannelDeleted {
        dm_channel_ref: DmChannelRef,
    },
    DmMembershipUpserted(FullDmChannelMembership),
    DmMembershipDeleted {
        dm_channel_ref: DmChannelRef,
        user_ref: UserRef,
    },
    /// Another user's presence status.
    PresenceStatusUpdated(UserPresenceStatus),
    /// The presence status the authenticated user chose.
    ChosenPresenceStatusUpdated {
        status: ChosenPresenceStatus,
    },
    /// The users typing in a text channel of a server or DM channel the
    /// authenticated user is in, which may include that user. Channels with
    /// no update have no one typing.
    PresenceTypingUpdated(ChannelTyping),
    /// Read positions of the authenticated user's that moved or gained
    /// marks, including those they start with in the text channels of a
    /// server or DM channel they join. Positions may be sent again
    /// unchanged. Updates and replies may arrive out of order, and may leave
    /// out marks, so clients keep the later position with the marks of both
    /// that are after it.
    ReadPositionsUpdated(Vec<ReadPosition>),
    /// Read positions of the authenticated user's that were dropped, because
    /// they left the threads that own their text channels.
    ReadPositionsDeleted {
        text_channel_refs: Vec<TextChannelRef>,
    },
    /// The authenticated user's home host connected to a host of some of
    /// their text channels. Positions there may have been left out of
    /// `ReadPositionsGetAll` or missed updates, so clients get them all
    /// again.
    ReadPositionsStale,
    /// Who is in the call of a voice channel of a server that the
    /// authenticated user is in.
    CallUpdated(ChannelCall),
    /// The authenticated user's home host connected to a host of some of their
    /// servers. Updates of its calls may have been missed, so clients get them
    /// again.
    CallsStale {
        host: Host,
    },
    /// A thread was started, edited, archived, or reopened, as a new message
    /// in an archived thread does before the message arrives. Messages don't
    /// otherwise send it again, so clients keep it current from
    /// `MessageUpserted`: a message after `latest_message` is new, so it
    /// becomes `latest_message` and adds one to `message_count`, and a
    /// message that becomes deleted takes one away. The starter message is
    /// its `starter_preview`.
    ThreadUpserted(ServerThread),
    /// A thread, its text channel, and the read positions in it were deleted.
    ThreadDeleted {
        server_ref: ServerRef,
        channel_id: ServerChannelId,
        thread_id: ServerThreadId,
        text_channel_id: TextChannelId,
    },
}

impl ClientWsUpdate {
    pub fn capability(&self) -> Capability {
        match self {
            Self::AssetUrlsUpdated { .. } => Capability::AssetsEvents,
            Self::UserUpserted(_) | Self::UserDeleted { .. } => {
                Capability::UsersEvents
            }
            Self::MembershipUpserted(_) | Self::MembershipDeleted { .. } => {
                Capability::MembershipsEvents
            }
            Self::ServerUpserted(_) | Self::ServerDeleted { .. } => {
                Capability::ServersEvents
            }
            Self::ServersMoved { .. } => Capability::ServersMove,
            Self::ChannelUpserted(_) | Self::ChannelDeleted { .. } => {
                Capability::ChannelsEvents
            }
            Self::MessageUpserted(_) => Capability::MessagesEvents,
            Self::ProfileUpserted(_) => Capability::ProfilesEvents,
            Self::DmChannelUpserted(_) | Self::DmChannelDeleted { .. } => {
                Capability::DmChannelsEvents
            }
            Self::DmMembershipUpserted(_)
            | Self::DmMembershipDeleted { .. } => {
                Capability::DmMembershipsEvents
            }
            Self::PresenceStatusUpdated(_)
            | Self::ChosenPresenceStatusUpdated { .. } => {
                Capability::PresenceStatus
            }
            Self::PresenceTypingUpdated(_) => Capability::PresenceTyping,
            Self::ReadPositionsUpdated(_)
            | Self::ReadPositionsDeleted { .. }
            | Self::ReadPositionsStale => Capability::ReadPositionsEvents,
            Self::CallUpdated(_) | Self::CallsStale { .. } => Capability::Calls,
            Self::ThreadUpserted(_) | Self::ThreadDeleted { .. } => {
                Capability::ThreadsEvents
            }
        }
    }
}

/// Federation websocket updates are push-only events
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum FederationWsUpdate {
    /// Like [`ClientWsUpdate::AssetUrlsUpdated`], for the members of the
    /// messages' server or DM channel on the receiving host.
    AssetUrlsUpdated {
        host: Host,
        #[serde(flatten)]
        owner: TextChannelOwner,
        #[serde(flatten)]
        urls: AssetUrls,
    },
    MembershipUpserted(FullServerMembership),
    MembershipDeleted {
        server_ref: ServerRef,
        user_ref: UserRef,
    },
    /// The names of the receiving host's users in each of the sending host's
    /// servers. It is sent first on every connection, so that the receiving
    /// host forgets memberships that ended without it hearing.
    ServerMembersListed(HashMap<ServerId, HashSet<String>>),
    ServerUpserted(Server),
    ServerDeleted {
        server_ref: ServerRef,
    },
    ChannelUpserted(ServerChannel),
    ChannelDeleted {
        server_ref: ServerRef,
        channel_id: ServerChannelId,
    },
    /// A message, with the owner of its text channel on the message's host.
    MessageUpserted {
        #[serde(flatten)]
        owner: TextChannelOwner,
        message: Message,
    },
    ProfileUpserted(OwnedProfile),
    DmChannelUpserted(DmChannel),
    DmChannelDeleted {
        dm_channel_ref: DmChannelRef,
    },
    DmMembershipUpserted(FullDmChannelMembership),
    DmMembershipDeleted {
        dm_channel_ref: DmChannelRef,
        user_ref: UserRef,
    },
    /// Like `ServerMembersListed`, for the sending host's DM channels.
    DmMembersListed(HashMap<DmChannelId, HashSet<String>>),
    /// The receiving host's users that the sending host has records of, or some
    /// of them if there are many. It is sent along with `CachedStateListed`, so
    /// that the receiving host says which it has changed or deleted without
    /// the sending host hearing.
    CachedUsersListed(Vec<CachedUser>),
    /// The versions of what the sending host has cached of the receiving
    /// host's state. It is sent on every connection, and regularly on those
    /// that stay open, so that the receiving host sends the updates for what
    /// is newer or missing, which the sending host missed or failed to apply.
    CachedStateListed(CachedState),
    /// When the latest messages in the text channels of the sending host's DM
    /// channels were created, for those later than what a
    /// `CachedStateListed` gave.
    LatestDmMessagesListed(HashMap<TextChannelId, Timestamp>),
    /// A user of the sending host was changed.
    RemoteUserUpserted(User),
    /// An account of the sending host was deleted.
    RemoteUserDeleted(UserAccount),
    /// A user's presence status, sent by their home host to the hosts of the
    /// servers and DM channels they are in.
    PresenceStatusUpdated(UserPresenceStatus),
    /// Presence statuses of the members of the sending host's servers and DM
    /// channels, for users on the receiving host.
    PresenceStatusesRelayed(Vec<RelayedPresenceStatus>),
    /// The text channels on the receiving host that a user is typing in,
    /// sent by their home host.
    PresenceTypingUpdated(UserTyping),
    /// Who is typing in a text channel of a server or DM channel on the
    /// sending host, for its members on the receiving host.
    PresenceTypingRelayed(OwnedChannelTyping),
    /// Who is in the call of a voice channel of the sending host's, for the
    /// members of what owns the channel on the receiving host.
    CallUpdated {
        #[serde(flatten)]
        owner: TextChannelOwner,
        call: ChannelCall,
    },
    /// The read positions that a user on the receiving host starts with in
    /// the text channels of a server or DM channel on the sending host, which
    /// they just joined: each channel's latest message.
    ///
    /// Like the membership update it follows, it is sent once, so a home host
    /// that misses it has no positions stored there.
    ReadPositionsSeeded {
        user_ref: UserRef,
        read_positions: Vec<OwnedReadPosition>,
    },
    ThreadUpserted(ServerThread),
    ThreadDeleted {
        server_ref: ServerRef,
        channel_id: ServerChannelId,
        thread_id: ServerThreadId,
        text_channel_id: TextChannelId,
    },
}

impl FederationWsUpdate {
    /// The host that owns what the update is about, which is the only host
    /// that may send it, or `None` for updates any host may send about what
    /// it relays, and for those whose parts the receiving host checks.
    pub fn owner(&self) -> Option<&Host> {
        Some(match self {
            Self::AssetUrlsUpdated { host, .. } => host,
            Self::MembershipUpserted(membership) => &membership.server.host,
            Self::MembershipDeleted { server_ref, .. }
            | Self::ServerDeleted { server_ref }
            | Self::ChannelDeleted { server_ref, .. }
            | Self::ThreadDeleted { server_ref, .. } => &server_ref.host,
            Self::ServerUpserted(server) => &server.host,
            Self::ThreadUpserted(thread) => &thread.host,
            Self::ChannelUpserted(channel) => &channel.host,
            Self::MessageUpserted { message, .. } => &message.host,
            Self::ProfileUpserted(profile) => &profile.host,
            Self::DmChannelUpserted(dm_channel) => &dm_channel.host,
            Self::DmChannelDeleted { dm_channel_ref }
            | Self::DmMembershipDeleted { dm_channel_ref, .. } => {
                &dm_channel_ref.host
            }
            Self::DmMembershipUpserted(membership) => {
                &membership.dm_channel.host
            }
            Self::RemoteUserUpserted(user) => &user.host,
            Self::RemoteUserDeleted(UserAccount { user_ref, .. })
            | Self::PresenceStatusUpdated(UserPresenceStatus {
                user_ref,
                ..
            })
            | Self::PresenceTypingUpdated(UserTyping { user_ref, .. }) => {
                &user_ref.host
            }
            Self::PresenceTypingRelayed(channel) => {
                &channel.typing.text_channel_ref.host
            }
            Self::CallUpdated { call, .. } => &call.voice_channel_ref.host,
            // Every position must be on the sending host, which the
            // receiving host checks.
            Self::ReadPositionsSeeded { .. }
            | Self::ServerMembersListed(_)
            | Self::DmMembersListed(_)
            | Self::CachedUsersListed(_)
            | Self::CachedStateListed(_)
            | Self::LatestDmMessagesListed(_)
            | Self::PresenceStatusesRelayed(_) => return None,
        })
    }

    pub fn capability(&self) -> Capability {
        match self {
            Self::AssetUrlsUpdated { .. } => Capability::AssetsEvents,
            Self::CachedUsersListed(_)
            | Self::RemoteUserUpserted(_)
            | Self::RemoteUserDeleted(_) => Capability::UsersEvents,
            Self::MembershipUpserted(_)
            | Self::MembershipDeleted { .. }
            | Self::ServerMembersListed(_)
            | Self::CachedStateListed(_)
            | Self::LatestDmMessagesListed(_) => Capability::MembershipsEvents,
            Self::ServerUpserted(_) | Self::ServerDeleted { .. } => {
                Capability::ServersEvents
            }
            Self::ChannelUpserted(_) | Self::ChannelDeleted { .. } => {
                Capability::ChannelsEvents
            }
            Self::MessageUpserted { .. } => Capability::MessagesEvents,
            Self::ProfileUpserted(_) => Capability::ProfilesEvents,
            Self::DmChannelUpserted(_) | Self::DmChannelDeleted { .. } => {
                Capability::DmChannelsEvents
            }
            Self::DmMembershipUpserted(_)
            | Self::DmMembershipDeleted { .. }
            | Self::DmMembersListed(_) => Capability::DmMembershipsEvents,
            Self::PresenceStatusUpdated(_)
            | Self::PresenceStatusesRelayed(_) => Capability::PresenceStatus,
            Self::PresenceTypingUpdated(_) | Self::PresenceTypingRelayed(_) => {
                Capability::PresenceTyping
            }
            Self::ReadPositionsSeeded { .. } => Capability::ReadPositionsEvents,
            Self::CallUpdated { .. } => Capability::Calls,
            Self::ThreadUpserted(_) | Self::ThreadDeleted { .. } => {
                Capability::ThreadsEvents
            }
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum ClientWsEnvelope {
    Hello(CapabilityHello),
    Welcome(CapabilityWelcome),
    Request {
        request_id: RequestId,
        request: ClientWsRequest,
    },
    Reply {
        request_id: RequestId,
        event_id: EventId,
        reply: ClientWsReply,
    },
    Error {
        request_id: Option<RequestId>,
        event_id: EventId,
        error: WsError,
    },
    Update {
        event_id: EventId,
        update: ClientWsUpdate,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum FederationWsEnvelope {
    Hello(CapabilityHello),
    Welcome(CapabilityWelcome),
    Request {
        request_id: RequestId,
        event_id: EventId,
        /// The sending host's user that the request is for, if any.
        delegated_user: Option<UserAccount>,
        request: FederationWsRequest,
    },
    Reply {
        request_id: RequestId,
        event_id: EventId,
        reply: FederationWsReply,
    },
    Error {
        request_id: Option<RequestId>,
        event_id: EventId,
        error: WsError,
    },
    Update {
        event_id: EventId,
        update: FederationWsUpdate,
    },
}

impl std::fmt::Debug for AuthTokenAccessRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthTokenAccessRequest")
            .field("access_token", &"[REDACTED]")
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::capability::{
        CapabilityHello,
        versions::{NEGOTIATION_VERSION, messages},
    };
    use crate::{
        call::{CallParticipantId, CallSecret, SfuId},
        channel::ServerChannelContent,
        message::{MessageContent, MessagePageCursor, MessagePagePosition},
    };
    use time::OffsetDateTime;

    fn host(host: &str) -> Host {
        Host::parse(host).unwrap()
    }

    fn server(host: &Host) -> Server {
        Server {
            id: ServerId::new(),
            host: host.clone(),
            title: "test".into(),
            description: None,
            visibility: crate::server::ServerVisibility::Public,
            discoverable: true,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn channel(host: &Host) -> ServerChannel {
        ServerChannel {
            id: ServerChannelId::new(),
            host: host.clone(),
            server_id: ServerId::new(),
            content: ServerChannelContent::Category,
            title: "test".into(),
            description: None,
            metadata: None,
            parent_channel_id: None,
            position: 0,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    fn message(host: &Host) -> Message {
        Message {
            id: MessageId::new(),
            host: host.clone(),
            text_channel_id: TextChannelId::new(),
            author: None,
            profile: None,
            reply_to: None,
            reply_preview: None,
            thread_id: None,
            metadata: None,
            attachments: Vec::new(),
            content: MessageContent::Active {
                body: "hi".into(),
                deleted_at: (),
            },
            created_at: OffsetDateTime::UNIX_EPOCH,
            displayed_created_at: None,
            updated_at: OffsetDateTime::UNIX_EPOCH,
            edited_at: None,
        }
    }

    fn user(host: &Host) -> User {
        User {
            display_name: None,
            name: "alice".into(),
            host: host.clone(),
            role: crate::user::UserRole::User,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
            synced_at: None,
        }
    }

    fn profile(host: &Host) -> UserProfile {
        UserProfile {
            user: user(host),
            bio: None,
        }
    }

    /// A read position in a DM channel on `host`.
    fn read_position(host: &Host) -> OwnedReadPosition {
        OwnedReadPosition {
            owner: TextChannelOwner::DmChannel(
                crate::dm_channel::DmChannelId::new(),
            ),
            channel_id: None,
            thread_id: None,
            read_position: crate::read_position::ReadPosition::new(
                TextChannelRef::new(host.clone(), TextChannelId::new()),
                Some(crate::read_position::MessagePosition {
                    id: MessageId::new(),
                    created_at: OffsetDateTime::UNIX_EPOCH,
                }),
            ),
        }
    }

    /// A membership of a server on `server_host` by a user on `user_host`.
    fn membership(
        server_host: &Host,
        user_host: &Host,
    ) -> FullServerMembership {
        FullServerMembership {
            server: server(server_host),
            user: user(user_host),
            profile: None,
            role: crate::server::ServerRole::Member,
            joined_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
            synced_at: None,
        }
    }

    fn channel_call(host: &Host) -> ChannelCall {
        ChannelCall {
            voice_channel_ref: VoiceChannelRef::new(
                host.clone(),
                VoiceChannelId::new(),
            ),
            revision: 1,
            call: None,
        }
    }

    #[test]
    fn updates_are_owned_by_the_host_of_their_resource() {
        let (a, b) = (host("a.example"), host("b.example"));
        let user_ref = UserRef::parse_subject("alice@b.example").unwrap();
        let server_ref = ServerRef::new(a.clone(), ServerId::new());
        for update in [
            FederationWsUpdate::ServerUpserted(server(&a)),
            FederationWsUpdate::ServerDeleted {
                server_ref: server_ref.clone(),
            },
            FederationWsUpdate::ChannelUpserted(channel(&a)),
            FederationWsUpdate::ChannelDeleted {
                server_ref: server_ref.clone(),
                channel_id: ServerChannelId::new(),
            },
            FederationWsUpdate::MembershipDeleted {
                server_ref: server_ref.clone(),
                user_ref: user_ref.clone(),
            },
            FederationWsUpdate::MessageUpserted {
                owner: TextChannelOwner::Server(ServerId::new()),
                message: message(&a),
            },
            // Owned by the channel's host, whoever is typing
            FederationWsUpdate::PresenceTypingRelayed(OwnedChannelTyping {
                owner: TextChannelOwner::Server(ServerId::new()),
                typing: crate::presence::ChannelTyping {
                    text_channel_ref: TextChannelRef::new(
                        a.clone(),
                        TextChannelId::new(),
                    ),
                    user_refs: vec![user_ref.clone()],
                },
            }),
            // Owned by the channel's host, whoever is in the call
            FederationWsUpdate::CallUpdated {
                owner: TextChannelOwner::Server(ServerId::new()),
                call: channel_call(&a),
            },
            // Owned by the server's host, whoever the member is
            FederationWsUpdate::MembershipUpserted(membership(&a, &b)),
        ] {
            assert_eq!(update.owner(), Some(&a), "{update:?}");
        }
        // A user's changes, deletion, and presence status belong to their home
        // host.
        assert_eq!(
            FederationWsUpdate::RemoteUserUpserted(user(&b)).owner(),
            Some(&b)
        );
        assert_eq!(
            FederationWsUpdate::RemoteUserDeleted(user(&b).into()).owner(),
            Some(&b)
        );
        assert_eq!(
            FederationWsUpdate::PresenceStatusUpdated(UserPresenceStatus {
                user_ref: user_ref.clone(),
                status: crate::presence::PresenceStatus::Online,
            })
            .owner(),
            Some(&b)
        );
        // So do the channels they are typing in, whichever hosts those are on.
        assert_eq!(
            FederationWsUpdate::PresenceTypingUpdated(UserTyping {
                user_ref,
                text_channel_ids: vec![TextChannelId::new()],
            })
            .owner(),
            Some(&b)
        );
    }

    #[test]
    fn thread_pages_flatten_their_query() {
        let channel_id = ServerChannelId::new();
        let after_id = ServerThreadId::new();
        let page = ServerThreadPageQuery {
            sort: crate::thread::ServerThreadSort::Created,
            unread_first: true,
            archived: Some(false),
            title: Some("export".into()),
            creator: Some("alice".into()),
            creator_exact: true,
            after_time: Some(OffsetDateTime::UNIX_EPOCH),
            after_id: Some(after_id),
            after_unread: true,
            limit: Some(10),
            ..Default::default()
        };
        let request = FederationWsRequest::ThreadsGetByChannel {
            channel_id,
            page: page.clone(),
            read_positions: None,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(
            value,
            serde_json::json!({
                "type": "threads_get_by_channel",
                "data": {
                    "channel_id": channel_id,
                    "sort": "created",
                    "direction": "descending",
                    "unread_first": true,
                    "archived": false,
                    "title": "export",
                    "creator": "alice",
                    "creator_exact": true,
                    "after_time": "1970-01-01T00:00:00Z",
                    "after_id": after_id,
                    "after_unread": true,
                    "limit": 10,
                },
            })
        );
        let FederationWsRequest::ThreadsGetByChannel { page: parsed, .. } =
            serde_json::from_value(value).unwrap()
        else {
            panic!("parsed another request");
        };
        assert_eq!(parsed, page);
    }

    #[test]
    fn read_positions_have_stable_wire_shapes() {
        let message_id = MessageId::new();
        let id = message_id.as_uuid().to_string();
        assert_eq!(
            serde_json::to_value(ClientWsRequest::ReadPositionsGetAll).unwrap(),
            serde_json::json!({ "type": "read_positions_get_all" })
        );
        assert_eq!(
            serde_json::to_value(ClientWsRequest::ReadPositionsSet {
                message_ref: crate::message::MessageRef::new(
                    host("a.example"),
                    message_id,
                ),
            })
            .unwrap(),
            serde_json::json!({
                "type": "read_positions_set",
                "data": { "message_ref": { "host": "a.example", "id": id } }
            })
        );
        assert_eq!(
            serde_json::to_value(ClientWsRequest::ReadPositionsMark {
                message_ref: crate::message::MessageRef::new(
                    host("a.example"),
                    message_id,
                ),
            })
            .unwrap(),
            serde_json::json!({
                "type": "read_positions_mark",
                "data": { "message_ref": { "host": "a.example", "id": id } }
            })
        );
        let text_channel_ref =
            TextChannelRef::new(host("a.example"), TextChannelId::new());
        let new_message = crate::message::NewMessage {
            author: UserRef::parse_subject("alice@a.example").unwrap(),
            body: "hi".into(),
            reply_to: None,
            metadata: None,
            attachments: Vec::new(),
            idempotency_key: None,
            profile_id: None,
            displayed_created_at: None,
        };
        let create = |mark_read| ClientWsRequest::MessagesCreate {
            text_channel_ref: text_channel_ref.clone(),
            new_message: new_message.clone(),
            mark_read,
        };
        // Left out unless set, and off when missing
        let plain = serde_json::to_value(create(false)).unwrap();
        assert!(plain["data"].get("mark_read").is_none());
        assert_eq!(
            serde_json::from_value::<ClientWsRequest>(plain).unwrap(),
            create(false)
        );
        assert_eq!(
            serde_json::to_value(create(true)).unwrap()["data"]["mark_read"],
            serde_json::json!(true)
        );
        assert_eq!(
            serde_json::to_value(ClientWsUpdate::ReadPositionsUpdated(vec![]))
                .unwrap(),
            serde_json::json!({ "type": "read_positions_updated", "data": [] })
        );
        let get_latest = FederationWsRequest::ReadPositionsGetLatest {
            before: OffsetDateTime::UNIX_EPOCH,
        };
        let wire = serde_json::json!({
            "type": "read_positions_get_latest",
            "data": { "before": "1970-01-01T00:00:00Z" }
        });
        assert_eq!(serde_json::to_value(&get_latest).unwrap(), wire);
        assert_eq!(
            serde_json::from_value::<FederationWsRequest>(wire).unwrap(),
            get_latest
        );
    }

    #[test]
    fn typing_indicators_have_stable_wire_shapes() {
        let text_channel_ref =
            TextChannelRef::new(host("a.example"), TextChannelId::new());
        let id = text_channel_ref.id.as_uuid().to_string();
        let channel_ref = serde_json::json!({ "host": "a.example", "id": id });
        assert_eq!(
            serde_json::to_value(ClientWsRequest::PresenceTypingUpdate {
                text_channel_refs: vec![text_channel_ref.clone()],
            })
            .unwrap(),
            serde_json::json!({
                "type": "presence_typing_update",
                "data": { "text_channel_refs": [channel_ref] }
            })
        );
        assert_eq!(
            serde_json::to_value(ClientWsReply::PresenceTypingUpdate).unwrap(),
            serde_json::json!({ "type": "presence_typing_update" })
        );
        assert_eq!(
            serde_json::to_value(ClientWsUpdate::PresenceTypingUpdated(
                crate::presence::ChannelTyping {
                    text_channel_ref: text_channel_ref.clone(),
                    user_refs: vec![
                        UserRef::parse_subject("alice@b.example").unwrap(),
                    ],
                }
            ))
            .unwrap(),
            serde_json::json!({
                "type": "presence_typing_updated",
                "data": {
                    "text_channel_ref": channel_ref,
                    "user_refs": [{ "name": "alice", "host": "b.example" }]
                }
            })
        );
        // Between hosts
        let alice = UserRef::parse_subject("alice@b.example").unwrap();
        let user_typing = UserTyping {
            user_ref: alice.clone(),
            text_channel_ids: vec![text_channel_ref.id],
        };
        let alice_json =
            serde_json::json!({ "name": "alice", "host": "b.example" });
        let user_typing_json = serde_json::json!({
            "user_ref": alice_json,
            "text_channel_ids": [id]
        });
        assert_eq!(
            serde_json::to_value(FederationWsUpdate::PresenceTypingUpdated(
                user_typing.clone()
            ))
            .unwrap(),
            serde_json::json!({
                "type": "presence_typing_updated",
                "data": user_typing_json
            })
        );
        let server_id = ServerId::new();
        let channel_typing = OwnedChannelTyping {
            owner: TextChannelOwner::Server(server_id),
            typing: crate::presence::ChannelTyping {
                text_channel_ref,
                user_refs: vec![alice],
            },
        };
        let channel_typing_json = serde_json::json!({
            "server_id": server_id.as_uuid().to_string(),
            "typing": {
                "text_channel_ref": channel_ref,
                "user_refs": [alice_json]
            }
        });
        assert_eq!(
            serde_json::to_value(FederationWsUpdate::PresenceTypingRelayed(
                channel_typing.clone()
            ))
            .unwrap(),
            serde_json::json!({
                "type": "presence_typing_relayed",
                "data": channel_typing_json
            })
        );
        assert_eq!(
            serde_json::to_value(FederationWsRequest::PresenceTypingGet)
                .unwrap(),
            serde_json::json!({ "type": "presence_typing_get" })
        );
        assert_eq!(
            serde_json::to_value(FederationWsReply::PresenceTypingGet(
                TypingSnapshot {
                    users: vec![user_typing],
                    channels: vec![channel_typing],
                }
            ))
            .unwrap(),
            serde_json::json!({
                "type": "presence_typing_get",
                "data": {
                    "users": [user_typing_json],
                    "channels": [channel_typing_json]
                }
            })
        );
    }

    #[test]
    fn message_updates_name_exactly_one_text_channel_owner() {
        let message = message(&host("a.example"));
        let message_json = serde_json::to_value(&message).unwrap();
        let server_id = ServerId::new();
        let dm_channel_id = DmChannelId::new();
        for (owner, field, id) in [
            (
                TextChannelOwner::Server(server_id),
                "server_id",
                server_id.as_uuid(),
            ),
            (
                TextChannelOwner::DmChannel(dm_channel_id),
                "dm_channel_id",
                dm_channel_id.as_uuid(),
            ),
        ] {
            let update = FederationWsUpdate::MessageUpserted {
                owner,
                message: message.clone(),
            };
            let wire = serde_json::json!({
                "type": "message_upserted",
                "data": { field: id.to_string(), "message": message_json }
            });
            assert_eq!(serde_json::to_value(&update).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<FederationWsUpdate>(wire).unwrap(),
                update
            );
        }
        for data in [
            serde_json::json!({ "message": message_json }),
            serde_json::json!({
                "server_id": server_id.as_uuid().to_string(),
                "dm_channel_id": dm_channel_id.as_uuid().to_string(),
                "message": message_json,
            }),
        ] {
            assert!(
                serde_json::from_value::<FederationWsUpdate>(
                    serde_json::json!({ "type": "message_upserted", "data": data })
                )
                .is_err()
            );
        }
    }

    #[test]
    fn relayed_typing_names_exactly_one_text_channel_owner() {
        let typing = crate::presence::ChannelTyping {
            text_channel_ref: TextChannelRef::new(
                host("a.example"),
                TextChannelId::new(),
            ),
            user_refs: Vec::new(),
        };
        let typing_json = serde_json::to_value(&typing).unwrap();
        let server_id = ServerId::new();
        let dm_channel_id = DmChannelId::new();
        for (owner, field, id) in [
            (
                TextChannelOwner::Server(server_id),
                "server_id",
                server_id.as_uuid(),
            ),
            (
                TextChannelOwner::DmChannel(dm_channel_id),
                "dm_channel_id",
                dm_channel_id.as_uuid(),
            ),
        ] {
            let update =
                FederationWsUpdate::PresenceTypingRelayed(OwnedChannelTyping {
                    owner,
                    typing: typing.clone(),
                });
            let wire = serde_json::json!({
                "type": "presence_typing_relayed",
                "data": { field: id.to_string(), "typing": typing_json }
            });
            assert_eq!(serde_json::to_value(&update).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<FederationWsUpdate>(wire).unwrap(),
                update
            );
        }
        for data in [
            serde_json::json!({ "typing": typing_json }),
            serde_json::json!({
                "server_id": server_id.as_uuid().to_string(),
                "dm_channel_id": dm_channel_id.as_uuid().to_string(),
                "typing": typing_json,
            }),
        ] {
            assert!(
                serde_json::from_value::<FederationWsUpdate>(
                    serde_json::json!({
                        "type": "presence_typing_relayed",
                        "data": data
                    })
                )
                .is_err()
            );
        }
    }

    #[test]
    fn statuses_requests_name_dm_channels_only_when_given() {
        let server_id = ServerId::new();
        let dm_channel_id = DmChannelId::new();
        // As hosts that don't know DM channels send and expect it
        let servers_only = serde_json::json!({
            "type": "presence_statuses_get",
            "data": { "server_ids": [server_id.as_uuid().to_string()] }
        });
        let request = FederationWsRequest::PresenceStatusesGet {
            server_ids: Some(vec![server_id]),
            dm_channel_ids: None,
        };
        assert_eq!(serde_json::to_value(&request).unwrap(), servers_only);
        assert_eq!(
            serde_json::from_value::<FederationWsRequest>(servers_only)
                .unwrap(),
            request
        );
        assert_eq!(
            serde_json::to_value(FederationWsRequest::PresenceStatusesGet {
                server_ids: None,
                dm_channel_ids: Some(vec![dm_channel_id]),
            })
            .unwrap(),
            serde_json::json!({
                "type": "presence_statuses_get",
                "data": {
                    "server_ids": null,
                    "dm_channel_ids": [dm_channel_id.as_uuid().to_string()]
                }
            })
        );
    }

    #[test]
    fn message_pages_are_flat_and_optional() {
        let text_channel_id = TextChannelId::new();
        use MessagePageCursor::*;
        use MessagePagePosition::*;
        let id = MessageId::new();
        let message = id.as_uuid().to_string();
        let time = OffsetDateTime::from_unix_timestamp(1_767_225_600).unwrap();
        for (field, cursor, value) in [
            ("before", Before(Message(id)), message.as_str()),
            ("after", After(Message(id)), &message),
            ("around", Around(Message(id)), &message),
            ("before_time", Before(Time(time)), "2026-01-01T00:00:00Z"),
            ("after_time", After(Time(time)), "2026-01-01T00:00:00Z"),
            ("around_time", Around(Time(time)), "2026-01-01T00:00:00Z"),
        ] {
            let request = FederationWsRequest::MessagesGetByTextChannel {
                text_channel_id,
                page: MessagePageQuery {
                    cursor: Some(cursor),
                    limit: Some(20),
                },
            };
            let wire = serde_json::json!({
                "type": "messages_get_by_text_channel",
                "data": {
                    "text_channel_id": text_channel_id.as_uuid().to_string(),
                    field: value,
                    "limit": 20
                }
            });
            assert_eq!(serde_json::to_value(&request).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<FederationWsRequest>(wire).unwrap(),
                request
            );
        }
        // Requests without a page
        let latest = serde_json::json!({
            "type": "messages_get_by_text_channel",
            "data": { "text_channel_id": text_channel_id.as_uuid().to_string() }
        });
        assert_eq!(
            serde_json::from_value::<FederationWsRequest>(latest.clone())
                .unwrap(),
            FederationWsRequest::MessagesGetByTextChannel {
                text_channel_id,
                page: MessagePageQuery::default(),
            }
        );
        assert_eq!(
            serde_json::to_value(
                FederationWsRequest::MessagesGetByTextChannel {
                    text_channel_id,
                    page: MessagePageQuery::default(),
                }
            )
            .unwrap(),
            latest
        );
    }

    /// A host that doesn't know a cursor must refuse it rather than ignore it
    /// and return the newest messages.
    #[test]
    fn message_pages_reject_unknown_fields_and_extra_cursors() {
        let id = MessageId::new().as_uuid().to_string();
        let text_channel_id = TextChannelId::new().as_uuid().to_string();
        let client = |page: serde_json::Value| {
            let mut data = serde_json::json!({
                "text_channel_ref": {
                    "host": "localhost",
                    "id": text_channel_id,
                },
            });
            data.as_object_mut()
                .unwrap()
                .extend(page.as_object().unwrap().clone());
            serde_json::from_value::<ClientWsRequest>(serde_json::json!({
                "type": "messages_get_by_text_channel",
                "data": data,
            }))
        };
        let federation = |page: serde_json::Value| {
            let mut data =
                serde_json::json!({ "text_channel_id": text_channel_id });
            data.as_object_mut()
                .unwrap()
                .extend(page.as_object().unwrap().clone());
            serde_json::from_value::<FederationWsRequest>(serde_json::json!({
                "type": "messages_get_by_text_channel",
                "data": data,
            }))
        };
        assert!(client(serde_json::json!({ "after": id })).is_ok());
        assert!(federation(serde_json::json!({ "around": id })).is_ok());
        for page in [
            serde_json::json!({ "since": id }),
            serde_json::json!({ "before": id, "after": id }),
            serde_json::json!({ "after": id, "around": id, "limit": 5 }),
            serde_json::json!({ "after_time": "9999-12-31T23:59:59-00:01" }),
            serde_json::json!({
                "before": id,
                "after_time": "2026-01-01T00:00:00Z",
            }),
            serde_json::json!({ "around_time": id }),
        ] {
            assert!(client(page.clone()).is_err(), "{page}");
            assert!(federation(page.clone()).is_err(), "{page}");
        }
    }

    #[test]
    fn replies_are_owned_only_if_all_their_resources_are() {
        let (a, b) = (host("a.example"), host("b.example"));
        assert!(FederationWsReply::ServersGetById(server(&a)).is_owned_by(&a));
        assert!(!FederationWsReply::ServersGetById(server(&b)).is_owned_by(&a));
        assert!(
            !FederationWsReply::ServersGetAll(vec![
                server(&a).into(),
                server(&b).into()
            ])
            .is_owned_by(&a)
        );
        assert!(
            !FederationWsReply::ServersGetWithChannels(ServerWithChannels {
                server: server(&a),
                channels: vec![channel(&a), channel(&b)],
            })
            .is_owned_by(&a)
        );
        assert!(
            !FederationWsReply::ChannelsMove(vec![channel(&b)]).is_owned_by(&a)
        );
        assert!(
            !FederationWsReply::MessagesGetByTextChannel(MessagePage {
                messages: vec![message(&b)],
                has_more_before: false,
                has_more_after: false,
            })
            .is_owned_by(&a)
        );
        assert!(FederationWsReply::MessagesDelete(message(&a)).is_owned_by(&a));
        assert!(
            FederationWsReply::MembershipsCreate(membership(&a, &b))
                .is_owned_by(&a)
        );
        assert!(
            !FederationWsReply::MembershipsCreate(membership(&b, &a))
                .is_owned_by(&a)
        );
        let calls = |calls| {
            FederationWsReply::CallsGetAll(HostCalls {
                is_available: true,
                revision: 1,
                calls,
            })
        };
        assert!(calls(vec![channel_call(&a)]).is_owned_by(&a));
        assert!(
            !calls(vec![channel_call(&a), channel_call(&b)]).is_owned_by(&a)
        );
        let joined = FederationWsReply::Calls(CallReply::Joined {
            call: channel_call(&b),
            participant_id: CallParticipantId::new(),
            join_token: CallSecret("secret".into()),
            sfu_id: SfuId::new(),
        });
        assert!(joined.is_owned_by(&b));
        assert!(!joined.is_owned_by(&a));
        assert!(!format!("{joined:?}").contains("secret"));
        assert!(FederationWsReply::UsersGetByRef(profile(&a)).is_owned_by(&a));
        assert!(!FederationWsReply::UsersGetByRef(profile(&b)).is_owned_by(&a));
        assert!(
            FederationWsReply::ReadPositionsLocate(read_position(&a))
                .is_owned_by(&a)
        );
        assert!(
            !FederationWsReply::ReadPositionsLocate(read_position(&b))
                .is_owned_by(&a)
        );
        assert!(
            !FederationWsReply::ReadPositionsGetLatest(vec![
                read_position(&a),
                read_position(&b),
            ])
            .is_owned_by(&a)
        );
        let summary = |host: &Host| ReadPositionSummary {
            text_channel_ref: TextChannelRef::new(
                host.clone(),
                TextChannelId::new(),
            ),
            channel_id: None,
            thread_id: None,
            read_message: None,
            read_marks: Vec::new(),
            latest_message: None,
            unread_count: 0,
        };
        assert!(
            !FederationWsReply::ReadPositionsGetSummaries(vec![
                summary(&a),
                summary(&b),
            ])
            .is_owned_by(&a)
        );
        // A typing snapshot names only the replying host's users and channels.
        let typing = |user_host: &Host, channel_host: &Host| {
            FederationWsReply::PresenceTypingGet(TypingSnapshot {
                users: vec![UserTyping {
                    user_ref: UserRef::new("alice".into(), user_host.clone()),
                    text_channel_ids: vec![TextChannelId::new()],
                }],
                channels: vec![OwnedChannelTyping {
                    owner: TextChannelOwner::Server(ServerId::new()),
                    typing: crate::presence::ChannelTyping {
                        text_channel_ref: TextChannelRef::new(
                            channel_host.clone(),
                            TextChannelId::new(),
                        ),
                        user_refs: Vec::new(),
                    },
                }],
            })
        };
        assert!(typing(&a, &a).is_owned_by(&a));
        assert!(!typing(&b, &a).is_owned_by(&a));
        assert!(!typing(&a, &b).is_owned_by(&a));
    }

    #[test]
    fn asset_urls_are_next_to_what_they_come_with() {
        let id = "00000000-0000-4000-8000-000000000001";
        let update = serde_json::json!({
            "type": "asset_urls_updated",
            "data": {
                "host": "a.example",
                "server_id": id,
                "deferred_asset_urls": [id],
            }
        });
        let parsed: FederationWsUpdate =
            serde_json::from_value(update.clone()).unwrap();
        assert_eq!(parsed.owner().unwrap().as_str(), "a.example");
        assert_eq!(serde_json::to_value(parsed).unwrap(), update);

        let reply = serde_json::json!({
            "type": "messages_get_by_text_channel",
            "data": {
                "messages": [],
                "has_more_before": false,
                "has_more_after": false,
                "asset_urls": [{
                    "asset_id": id,
                    "url": "https://a.example/file",
                    "expires_at": "2026-12-31T00:00:00Z",
                }],
            }
        });
        let parsed: ClientWsReply =
            serde_json::from_value(reply.clone()).unwrap();
        assert_eq!(serde_json::to_value(parsed).unwrap(), reply);
    }

    #[test]
    fn auth_token_access_request_debug_redacts_access_token() {
        let request = AuthTokenAccessRequest {
            access_token: "secret-token".into(),
        };

        let debug = format!("{request:?}");

        assert!(debug.contains("[REDACTED]"));
        assert!(!debug.contains("secret-token"));
    }

    #[test]
    fn capability_hello_has_stable_bootstrap_shape() {
        let envelope = ClientWsEnvelope::Hello(CapabilityHello {
            negotiation_version: NEGOTIATION_VERSION,
            capabilities: BTreeMap::from([(
                "messages.read".into(),
                vec![messages::READ_VERSION],
            )]),
        });

        assert_eq!(
            serde_json::to_value(envelope).unwrap(),
            serde_json::json!({
                "type": "hello",
                "data": {
                    "negotiation_version": 1,
                    "capabilities": { "messages.read": ["2026.12.31"] }
                }
            })
        );
    }
}
