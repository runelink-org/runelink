//! Actors that serialize every mutation of local servers, DM channels, and
//! users.
//!
//! Each local server has a server actor for the server itself, its channel
//! tree, and its memberships, and each local DM channel has a DM channel actor
//! for the DM channel and its memberships. Each text channel has a channel
//! actor for that channel's messages and their reactions, which belongs to the
//! server or DM channel that owns the text channel (its owner). Every actor
//! runs one operation at a time, so its changes commit and fan out in the same
//! order.
//!
//! An owner's actors share its [`OwnerState`] behind a read-write lock. The
//! owner's actor holds the write side for each operation and channel actors
//! hold the read side, so channels run in parallel with each other, while an
//! owner operation runs alone and every message lands entirely before or after
//! it. A message that reopens its archived thread changes the owner too, so its
//! channel actor holds the write side for it.
//!
//! Operations get an [`ActorCtx`] rather than the `AppState`, which leaves them
//! no way to send a federation request: an actor must never wait on the
//! network, because that would stall every other change it serializes. Reads
//! do not go through actors.
//!
//! Each user has a user actor for changing them, which may wait on owner
//! actors to remove a deleted user's memberships first. Owner actors never
//! wait on user actors.
//!
//! Lock order: the registry, then an owner's state. An actor never takes the
//! registry while it holds its owner's state.
//!
//! Actors serialize changes within one process only, and no database locks
//! back them up, so only one process may serve a database at a time.

mod channel;
mod dm_channel;
mod reactions;
mod server;
mod user;

use std::{
    collections::{BTreeSet, HashMap, HashSet},
    sync::Arc,
};

use runelink_types::{
    asset::AssetUrls,
    ban::{ServerBan, ServerBanTarget},
    channel::{
        NewServerChannel, ServerChannel, ServerChannelId, ServerChannelMove,
        ServerChannelUpdate, TextChannelId, TextChannelOwner,
    },
    dm_channel::{
        DmChannel, DmChannelId, DmChannelMembershipUpdate, DmChannelRole,
        DmChannelUpdate, FullDmChannelMembership,
    },
    document::{Document, DocumentUpdate},
    host::Host,
    invite::{NewServerInvite, ServerInvite, ServerInviteUpdate},
    message::{Message, MessageId, MessageUpdate, NewMessage},
    profile::{FullProfile, OwnedProfile, Profile, ProfileId, ProfileUpdate},
    reaction::{MessageReactions, ReactionChange},
    server::{
        FullServerMembership, NewServer, NewServerMembership, Server, ServerId,
        ServerMembershipUpdate, ServerMove, ServerRef, ServerUpdate,
    },
    thread::{
        CreatedServerThread, NewServerThread, ServerThread, ServerThreadId,
        ServerThreadUpdate,
    },
    user::{NewUser, User, UserAccount, UserProfile, UserRef, UserUpdate},
    ws::{ClientWsUpdate, FederationWsUpdate},
};
use sqlx::{PgConnection, Postgres, Transaction};
use tokio::sync::{Mutex, RwLock, RwLockWriteGuard, mpsc, oneshot};

use crate::{
    asset_storage::{AssetStorage, SignedUrls, urls_or_none},
    auth::{Authorization, Facts, Role},
    config::HostConfig,
    db::{self, DbPool},
    error::{ApiError, ApiResult},
    queries,
    ws::{ClientWsManager, FederationWsManager},
};

use channel::{ChannelOp, ChannelOutput, MessageOp};
use dm_channel::{DmChannelActor, DmChannelOp, DmChannelOutput};
use server::{ServerActor, ServerOp, ServerOutput};
pub use user::FirstLogin;
use user::{UserOp, UserOutput};

/// Callers wait for room once this many operations are queued for an actor.
const MAILBOX_CAPACITY: usize = 256;

/// Everything an operation may use: the database and non-blocking fanout.
#[derive(Clone, Debug)]
pub struct ActorCtx {
    db_pool: Arc<DbPool>,
    config: Arc<HostConfig>,
    asset_storage: Arc<dyn AssetStorage>,
    client_ws_manager: ClientWsManager,
    federation_ws_manager: FederationWsManager,
}

impl ActorCtx {
    pub fn new(
        db_pool: Arc<DbPool>,
        config: Arc<HostConfig>,
        asset_storage: Arc<dyn AssetStorage>,
        client_ws_manager: ClientWsManager,
        federation_ws_manager: FederationWsManager,
    ) -> Self {
        Self {
            db_pool,
            config,
            asset_storage,
            client_ws_manager,
            federation_ws_manager,
        }
    }

    /// Send updates to their recipients (best effort, never waits on the
    /// network).
    async fn fanout(&self, targets: &Targets, updates: Vec<Update>) {
        for update in updates {
            if let FederationWsUpdate::MessageUpserted { owner, message } =
                &update.federation
                && !message.attachments.is_empty()
            {
                self.send_asset_urls(targets, *owner, message).await;
            }
            self.send(targets, update).await;
        }
    }

    async fn send(&self, targets: &Targets, update: Update) {
        let _ = self
            .client_ws_manager
            .send_update_to_users(&targets.local_users, update.client)
            .await;
        self.federation_ws_manager
            .send_update_to_hosts(&targets.remote_hosts, update.federation)
            .await;
    }

    /// Send the URLs of a message's attachments, or promise them and send them
    /// once they are signed. Everyone gets the same ones.
    async fn send_asset_urls(
        &self,
        targets: &Targets,
        owner: TextChannelOwner,
        message: &Message,
    ) {
        let host = message.host.clone();
        let assets = message.attachments.clone();
        let asset_ids: Vec<_> = assets.iter().map(|asset| asset.id).collect();
        let urls = match self.asset_storage.sign_urls(assets, None, false) {
            SignedUrls::Ready(urls) => urls_or_none(urls),
            SignedUrls::Deferred(urls) => {
                let promise = AssetUrls {
                    deferred_asset_urls: asset_ids,
                    ..Default::default()
                };
                let update = asset_urls_updated(host.clone(), owner, promise);
                self.send(targets, update).await;
                let (ctx, targets) = (self.clone(), targets.clone());
                tokio::spawn(async move {
                    let urls = urls_or_none(urls.await);
                    ctx.send(&targets, asset_urls_updated(host, owner, urls))
                        .await;
                });
                return;
            }
        };
        self.send(targets, asset_urls_updated(host, owner, urls))
            .await;
    }
}

/// An update for clients and the matching one for peer hosts.
struct Update {
    client: ClientWsUpdate,
    federation: FederationWsUpdate,
}

fn message_upserted(owner: TextChannelOwner, message: Message) -> Update {
    Update {
        client: ClientWsUpdate::MessageUpserted(message.clone()),
        federation: FederationWsUpdate::MessageUpserted { owner, message },
    }
}

fn asset_urls_updated(
    host: Host,
    owner: TextChannelOwner,
    urls: AssetUrls,
) -> Update {
    Update {
        client: ClientWsUpdate::AssetUrlsUpdated {
            host: host.clone(),
            urls: urls.clone(),
        },
        federation: FederationWsUpdate::AssetUrlsUpdated { host, owner, urls },
    }
}

/// A message profile was changed. Its messages stay as they are.
fn profile_upserted(
    host: &Host,
    owner: TextChannelOwner,
    profile: Profile,
) -> Update {
    let profile = OwnedProfile {
        host: host.clone(),
        owner,
        profile,
    };
    Update {
        client: ClientWsUpdate::ProfileUpserted(profile.clone()),
        federation: FederationWsUpdate::ProfileUpserted(profile),
    }
}

/// Check that an author can send a message with what it shows in place of
/// them and its time, which only admins choose.
async fn check_displayed(
    conn: &mut PgConnection,
    owner: TextChannelOwner,
    state: &OwnerState,
    message: &NewMessage,
) -> ApiResult<()> {
    if message.profile_id.is_none() && message.displayed_created_at.is_none() {
        return Ok(());
    }
    if state.members.get(&message.author) != Some(&Role::Admin) {
        return Err(ApiError::Forbidden(
            "Only admins can choose the profile or time that a message shows"
                .into(),
        ));
    }
    if let Some(profile_id) = message.profile_id
        && !queries::profiles::is_message_profile(conn, owner, profile_id)
            .await?
    {
        return Err(ApiError::BadRequest("Message profile not found".into()));
    }
    Ok(())
}

fn thread_upserted(thread: ServerThread) -> Update {
    Update {
        client: ClientWsUpdate::ThreadUpserted(thread.clone()),
        federation: FederationWsUpdate::ThreadUpserted(thread),
    }
}

/// The recipients of an owner's updates.
#[derive(Clone, Debug, Default)]
struct Targets {
    local_users: Vec<UserRef>,
    remote_hosts: BTreeSet<Host>,
}

impl Targets {
    fn add(&mut self, config: &HostConfig, user_ref: &UserRef) {
        if config.locality(&user_ref.host).is_local() {
            self.local_users.push(user_ref.clone());
        } else {
            self.remote_hosts.insert(user_ref.host.clone());
        }
    }
}

/// What an owner's actors know about it, kept current by them under the write
/// lock.
#[derive(Debug, Default)]
struct OwnerState {
    /// Set once the owner's actor stops: the owner is gone, its creation
    /// failed, or its state can no longer be trusted. Every operation then
    /// fails and the owner's actors stop, and later operations start new ones
    /// from the database.
    stopped: bool,
    members: HashMap<UserRef, Role>,
    text_channels: HashSet<TextChannelId>,
    /// The text channels of archived threads, which a new message reopens.
    archived_text_channels: HashSet<TextChannelId>,
    /// The text channels of forums, where only starting a post sends a
    /// message.
    forum_text_channels: HashSet<TextChannelId>,
}

impl OwnerState {
    /// Load an owner's state. Fails with `NotFound` for unknown owners.
    async fn load(ctx: &ActorCtx, owner: TextChannelOwner) -> ApiResult<Self> {
        let mut tx = db::begin_snapshot(&ctx.db_pool).await?;
        let (members, text_channels, archived, forums) = match owner {
            TextChannelOwner::Server(server_id) => {
                queries::servers::get_by_id(&mut *tx, &ctx.config, server_id)
                    .await?;
                let members =
                    queries::memberships::get_local_roles(&mut *tx, server_id)
                        .await?
                        .into_iter()
                        .map(|(user, role)| (user, role.into()))
                        .collect();
                let text_channels = queries::channels::get_text_channel_ids(
                    &mut *tx, server_id,
                )
                .await?;
                let archived = queries::threads::get_archived_text_channel_ids(
                    &mut *tx, server_id,
                )
                .await?;
                let forums = queries::channels::get_forum_text_channel_ids(
                    &mut *tx, server_id,
                )
                .await?;
                (members, text_channels, archived, forums)
            }
            TextChannelOwner::DmChannel(dm_channel_id) => {
                let dm_channel = queries::dm_channels::get_by_id(
                    &mut *tx,
                    ctx.config.public_host(),
                    dm_channel_id,
                )
                .await?;
                let members =
                    queries::dm_channels::get_roles(&mut *tx, dm_channel_id)
                        .await?
                        .into_iter()
                        .map(|(user, role)| (user, role.into()))
                        .collect();
                let text_channels = vec![dm_channel.text_channel_id];
                (members, text_channels, Vec::new(), Vec::new())
            }
        };
        tx.commit().await?;
        Ok(Self {
            stopped: false,
            members,
            text_channels: text_channels.into_iter().collect(),
            archived_text_channels: archived.into_iter().collect(),
            forum_text_channels: forums.into_iter().collect(),
        })
    }

    fn targets(&self, config: &HostConfig) -> Targets {
        let mut targets = Targets::default();
        for user in self.members.keys() {
            targets.add(config, user);
        }
        targets
    }
}

type SharedState = Arc<RwLock<OwnerState>>;

/// An operation, what it was authorized with, and where to send its result.
struct Envelope<Op, Output> {
    op: Op,
    auth: Authorization,
    reply: oneshot::Sender<ApiResult<Output>>,
}

/// Facts for checking an operation's authorization again inside its actor,
/// against the actor's current state.
struct ActorFacts<'a> {
    conn: &'a mut PgConnection,
    host: &'a Host,
    /// The actor's owner, which is on this host.
    owner: TextChannelOwner,
    state: &'a OwnerState,
}

impl Facts for ActorFacts<'_> {
    fn owner(&self) -> Option<TextChannelOwner> {
        Some(self.owner)
    }

    async fn user(&mut self, user_ref: &UserRef) -> ApiResult<Option<User>> {
        queries::users::find_by_ref(&mut *self.conn, user_ref.clone()).await
    }

    /// Actors only know their own owner's members, so requirements on any
    /// other owner fail.
    async fn role(
        &mut self,
        host: &Host,
        owner: TextChannelOwner,
        user_ref: &UserRef,
    ) -> ApiResult<Option<Role>> {
        if host != self.host || owner != self.owner {
            return Ok(None);
        }
        Ok(self.state.members.get(user_ref).copied())
    }

    async fn is_listed(&mut self, server_id: ServerId) -> ApiResult<bool> {
        queries::servers::is_listed(&mut *self.conn, server_id).await
    }
}

/// How a committed operation changes its owner's state.
enum Change {
    /// Adds a member or changes their role.
    AddMember(UserRef, Role),
    RemoveMember(UserRef),
    AddTextChannel(TextChannelId),
    AddForumTextChannel(TextChannelId),
    RemoveTextChannel(TextChannelId),
    /// Archives or reopens a thread's text channel.
    ArchiveTextChannel(TextChannelId, bool),
    Delete,
}

/// The result of an operation, applied once its transaction commits.
struct Outcome<Output> {
    output: Output,
    updates: Vec<Update>,
    /// Updates for one user only, sent after those for every member.
    user_updates: Vec<(UserRef, Update)>,
    changes: Vec<Change>,
}

impl<Output> Outcome<Output> {
    fn new(output: Output, update: Update) -> Self {
        Self {
            output,
            updates: vec![update],
            user_updates: Vec::new(),
            changes: Vec::new(),
        }
    }

    /// An outcome that changed nothing, such as a retry, so that no one is
    /// told.
    fn unchanged(output: Output) -> Self {
        Self {
            output,
            updates: Vec::new(),
            user_updates: Vec::new(),
            changes: Vec::new(),
        }
    }

    fn with_change(mut self, change: Change) -> Self {
        self.changes.push(change);
        self
    }

    fn with_user_update(mut self, user_ref: UserRef, update: Update) -> Self {
        self.user_updates.push((user_ref, update));
        self
    }

    /// Start a member who just joined at the latest message in each of the
    /// owner's text channels. A local member's read positions are stored
    /// with their membership, and a remote member's are sent to their home
    /// host.
    async fn with_seeded_read_positions(
        self,
        ctx: &ActorCtx,
        conn: &mut PgConnection,
        owner: TextChannelOwner,
        user_ref: UserRef,
    ) -> ApiResult<Self> {
        let host = ctx.config.public_host();
        let positions =
            queries::read_positions::latest(&mut *conn, host, owner).await?;
        if positions.is_empty() {
            return Ok(self);
        }
        if ctx.config.locality(&user_ref.host).is_local() {
            for position in &positions {
                queries::read_positions::upsert_local(
                    &mut *conn,
                    &user_ref,
                    position,
                    queries::read_positions::PositionWrite::Advance,
                )
                .await?;
            }
        }
        let update = Update {
            client: ClientWsUpdate::ReadPositionsUpdated(
                positions
                    .iter()
                    .map(|position| position.read_position.clone())
                    .collect(),
            ),
            federation: FederationWsUpdate::ReadPositionsSeeded {
                user_ref: user_ref.clone(),
                read_positions: positions,
            },
        };
        Ok(self.with_user_update(user_ref, update))
    }
}

/// The actor of a kind of owner: servers or DM channels.
trait OwnerActor: 'static {
    type Id: Copy + Send + Sync + 'static;
    type Op: Send + 'static;
    type Output: Send + 'static;

    fn owner(id: Self::Id) -> TextChannelOwner;

    /// The actor's mailbox, if `mailbox` is of this kind of owner.
    fn mailbox(mailbox: &OwnerMailbox) -> Option<OwnerSender<Self>>;

    /// Whether the operation creates the owner, which stops the actor if it
    /// fails.
    fn creates(op: &Self::Op) -> bool;

    /// Run one operation in its own transaction, which is left to commit.
    fn execute(
        ctx: &ActorCtx,
        id: Self::Id,
        state: &OwnerState,
        op: Self::Op,
        auth: Authorization,
    ) -> impl Future<
        Output = ApiResult<(
            Transaction<'static, Postgres>,
            Outcome<Self::Output>,
        )>,
    > + Send;
}

type OwnerInbox<A> =
    mpsc::Receiver<Envelope<<A as OwnerActor>::Op, <A as OwnerActor>::Output>>;
type OwnerSender<A> =
    mpsc::Sender<Envelope<<A as OwnerActor>::Op, <A as OwnerActor>::Output>>;

fn spawn_owner<A: OwnerActor>(
    ctx: ActorCtx,
    registry: Arc<Mutex<Registry>>,
    id: A::Id,
    state: SharedState,
) -> OwnerSender<A> {
    let (mailbox, inbox) = mpsc::channel(MAILBOX_CAPACITY);
    tokio::spawn(run_owner::<A>(ctx, registry, id, state, inbox));
    mailbox
}

async fn run_owner<A: OwnerActor>(
    ctx: ActorCtx,
    registry: Arc<Mutex<Registry>>,
    id: A::Id,
    state: SharedState,
    mut inbox: OwnerInbox<A>,
) {
    let owner = A::owner(id);
    while let Some(Envelope { op, auth, reply }) = inbox.recv().await {
        let mut guard = StopOnPanic(state.write().await);
        let state = &mut *guard.0;
        if state.stopped {
            let _ = reply.send(Err(stopped()));
            continue;
        }
        let creating = A::creates(&op);
        let mut untrusted = false;
        let result = match A::execute(&ctx, id, state, op, auth).await {
            Ok((tx, outcome)) => match tx.commit().await {
                Ok(()) => Ok(outcome),
                Err(error) => {
                    // The commit may have gone through anyway, so the state
                    // is reloaded rather than trusted. If that fails too, the
                    // owner's actors stop and start again from the database.
                    match OwnerState::load(&ctx, owner).await {
                        Ok(loaded) => *state = loaded,
                        Err(error) => {
                            log::warn!(
                                "Stopping {owner:?}'s actors after a failed commit: {error}"
                            );
                            untrusted = true;
                        }
                    }
                    Err(error.into())
                }
            },
            Err(error) => Err(error),
        };
        let mut stop = untrusted || (creating && result.is_err());
        let mut removed_channels = Vec::new();
        match result {
            Ok(Outcome {
                output,
                updates,
                user_updates,
                changes,
            }) => {
                // Members who leave still hear about it, and new ones hear
                // about joining.
                let mut targets = state.targets(&ctx.config);
                for change in changes {
                    match change {
                        Change::AddMember(user, role) => {
                            if !state.members.contains_key(&user) {
                                targets.add(&ctx.config, &user);
                            }
                            state.members.insert(user, role);
                        }
                        Change::RemoveMember(user) => {
                            state.members.remove(&user);
                        }
                        Change::AddTextChannel(id) => {
                            state.text_channels.insert(id);
                        }
                        Change::AddForumTextChannel(id) => {
                            state.text_channels.insert(id);
                            state.forum_text_channels.insert(id);
                        }
                        Change::RemoveTextChannel(id) => {
                            state.text_channels.remove(&id);
                            state.archived_text_channels.remove(&id);
                            state.forum_text_channels.remove(&id);
                            removed_channels.push(id);
                        }
                        Change::ArchiveTextChannel(id, true) => {
                            state.archived_text_channels.insert(id);
                        }
                        Change::ArchiveTextChannel(id, false) => {
                            state.archived_text_channels.remove(&id);
                        }
                        Change::Delete => stop = true,
                    }
                }
                ctx.fanout(&targets, updates).await;
                for (user_ref, update) in user_updates {
                    let mut targets = Targets::default();
                    targets.add(&ctx.config, &user_ref);
                    ctx.fanout(&targets, vec![update]).await;
                }
                let _ = reply.send(Ok(output));
            }
            Err(error) => {
                let _ = reply.send(Err(error));
            }
        }
        if stop {
            state.stopped = true;
            removed_channels.extend(state.text_channels.drain());
        }
        drop(guard);

        if stop || !removed_channels.is_empty() {
            let mut registry = registry.lock().await;
            for id in &removed_channels {
                registry.channels.remove(id);
            }
            if stop {
                registry.owners.remove(&owner);
                registry.stopped_owners += 1;
                // Operations already queued find the owner gone.
                inbox.close();
            }
        }
    }
}

/// An owner actor's hold on its state. If the actor panics, possibly after a
/// commit that its state doesn't reflect yet, the state is marked stopped as it
/// would be for an untrusted state. Its channel actors then refuse operations
/// and stop until the actor is replaced and the state reloaded.
struct StopOnPanic<'a>(RwLockWriteGuard<'a, OwnerState>);

impl Drop for StopOnPanic<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            self.0.stopped = true;
            self.0.text_channels.clear();
        }
    }
}

/// Begin an operation's transaction and check its authorization against the
/// owner's current state.
async fn begin_checked(
    ctx: &ActorCtx,
    owner: TextChannelOwner,
    state: &OwnerState,
    auth: &Authorization,
) -> ApiResult<Transaction<'static, Postgres>> {
    let mut tx = ctx.db_pool.begin().await?;
    check_auth(ctx, owner, state, auth, &mut tx).await?;
    Ok(tx)
}

/// Check an operation's authorization against the owner's current state.
async fn check_auth(
    ctx: &ActorCtx,
    owner: TextChannelOwner,
    state: &OwnerState,
    auth: &Authorization,
    conn: &mut PgConnection,
) -> ApiResult<()> {
    let mut facts = ActorFacts {
        conn,
        host: ctx.config.public_host(),
        owner,
        state,
    };
    auth.check(&ctx.config, &mut facts).await
}

type ServerMailbox = OwnerSender<ServerActor>;
type DmChannelMailbox = OwnerSender<DmChannelActor>;
type ChannelMailbox = mpsc::Sender<Envelope<ChannelOp, ChannelOutput>>;
type UserMailbox = mpsc::Sender<Envelope<UserOp, UserOutput>>;

#[derive(Clone, Debug)]
enum OwnerMailbox {
    Server(ServerMailbox),
    DmChannel(DmChannelMailbox),
}

impl OwnerMailbox {
    fn is_closed(&self) -> bool {
        match self {
            Self::Server(mailbox) => mailbox.is_closed(),
            Self::DmChannel(mailbox) => mailbox.is_closed(),
        }
    }
}

#[derive(Clone, Debug)]
struct OwnerEntry {
    mailbox: OwnerMailbox,
    state: SharedState,
}

/// The running actors. Idle owner and channel actors are only a parked task
/// and a channel, so they stay around until their owner or channel is deleted
/// (or an owner's state can no longer be trusted), while user actors stop once
/// idle. A closed mailbox belongs to an actor that stopped or panicked and is
/// replaced.
#[derive(Debug, Default)]
struct Registry {
    owners: HashMap<TextChannelOwner, OwnerEntry>,
    /// Counts owner actors that stopped, to tell whether one did during a
    /// load.
    stopped_owners: u64,
    channels: HashMap<TextChannelId, ChannelMailbox>,
    users: HashMap<UserRef, UserMailbox>,
}

/// The actors of a host's local servers, DM channels, and users, started on
/// first use.
#[derive(Clone, Debug)]
pub struct Actors {
    ctx: ActorCtx,
    registry: Arc<Mutex<Registry>>,
}

impl Actors {
    pub fn new(ctx: ActorCtx) -> Self {
        Self {
            ctx,
            registry: Arc::default(),
        }
    }

    /// Create a server with `creator` as its admin.
    pub async fn create_server(
        &self,
        new_server: NewServer,
        creator: UserRef,
        auth: Authorization,
    ) -> ApiResult<Server> {
        // The actor exists before the server does, so nothing can overtake
        // the creation's updates. Nobody else knows the new ID yet.
        let op = ServerOp::Create {
            new_server,
            creator,
        };
        match self
            .create_owner::<ServerActor>(ServerId::new(), op, auth)
            .await?
        {
            ServerOutput::Server(server) => Ok(server),
            output => Err(unexpected(output)),
        }
    }

    pub async fn update_server(
        &self,
        server_id: ServerId,
        update: ServerUpdate,
        auth: Authorization,
    ) -> ApiResult<Server> {
        let op = ServerOp::Update(update);
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Server(server) => Ok(server),
            output => Err(unexpected(output)),
        }
    }

    pub async fn delete_server(
        &self,
        server_id: ServerId,
        auth: Authorization,
    ) -> ApiResult<()> {
        match self.server_op(server_id, ServerOp::Delete, auth).await? {
            ServerOutput::Done => Ok(()),
            output => Err(unexpected(output)),
        }
    }

    pub async fn create_channel(
        &self,
        server_id: ServerId,
        new_channel: NewServerChannel,
        auth: Authorization,
    ) -> ApiResult<ServerChannel> {
        let op = ServerOp::CreateChannel(new_channel);
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Channel(channel) => Ok(channel),
            output => Err(unexpected(output)),
        }
    }

    pub async fn update_channel(
        &self,
        server_id: ServerId,
        channel_id: ServerChannelId,
        update: ServerChannelUpdate,
        auth: Authorization,
    ) -> ApiResult<ServerChannel> {
        let op = ServerOp::UpdateChannel { channel_id, update };
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Channel(channel) => Ok(channel),
            output => Err(unexpected(output)),
        }
    }

    /// Replace a document's text.
    pub async fn update_document(
        &self,
        server_id: ServerId,
        channel_id: ServerChannelId,
        update: DocumentUpdate,
        auth: Authorization,
    ) -> ApiResult<Document> {
        let op = ServerOp::UpdateDocument { channel_id, update };
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Document(document) => Ok(document),
            output => Err(unexpected(output)),
        }
    }

    /// Move a channel, returning every channel whose placement changed.
    pub async fn move_channel(
        &self,
        server_id: ServerId,
        channel_id: ServerChannelId,
        channel_move: ServerChannelMove,
        auth: Authorization,
    ) -> ApiResult<Vec<ServerChannel>> {
        let op = ServerOp::MoveChannel {
            channel_id,
            channel_move,
        };
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Channels(channels) => Ok(channels),
            output => Err(unexpected(output)),
        }
    }

    pub async fn delete_channel(
        &self,
        server_id: ServerId,
        channel_id: ServerChannelId,
        auth: Authorization,
    ) -> ApiResult<()> {
        let op = ServerOp::DeleteChannel(channel_id);
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Done => Ok(()),
            output => Err(unexpected(output)),
        }
    }

    /// Start a thread beneath a server channel, with its first message if
    /// one is given.
    pub async fn create_thread(
        &self,
        server_id: ServerId,
        channel_id: ServerChannelId,
        new_thread: NewServerThread,
        creator: UserRef,
        auth: Authorization,
    ) -> ApiResult<CreatedServerThread> {
        let op = ServerOp::CreateThread {
            channel_id,
            new_thread: Box::new(new_thread),
            creator,
        };
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::CreatedThread(created) => Ok(*created),
            output => Err(unexpected(output)),
        }
    }

    pub async fn update_thread(
        &self,
        server_id: ServerId,
        thread_id: ServerThreadId,
        update: ServerThreadUpdate,
        auth: Authorization,
    ) -> ApiResult<ServerThread> {
        let op = ServerOp::UpdateThread { thread_id, update };
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Thread(thread) => Ok(*thread),
            output => Err(unexpected(output)),
        }
    }

    pub async fn delete_thread(
        &self,
        server_id: ServerId,
        thread_id: ServerThreadId,
        auth: Authorization,
    ) -> ApiResult<()> {
        let op = ServerOp::DeleteThread(thread_id);
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Done => Ok(()),
            output => Err(unexpected(output)),
        }
    }

    /// Add a member. A remote user's record is stored along with the
    /// membership.
    pub async fn create_membership(
        &self,
        new_membership: NewServerMembership,
        remote_user: Option<User>,
        by_host_admin: bool,
        auth: Authorization,
    ) -> ApiResult<FullServerMembership> {
        let server_id = new_membership.server_ref.id;
        let op = ServerOp::CreateMembership {
            new_membership,
            remote_user,
            by_host_admin,
        };
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Membership(membership) => Ok(*membership),
            output => Err(unexpected(output)),
        }
    }

    pub async fn update_membership(
        &self,
        server_id: ServerId,
        user_ref: UserRef,
        update: ServerMembershipUpdate,
        auth: Authorization,
    ) -> ApiResult<FullServerMembership> {
        let op = ServerOp::UpdateMembership { user_ref, update };
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Membership(membership) => Ok(*membership),
            output => Err(unexpected(output)),
        }
    }

    pub async fn update_member_profile(
        &self,
        server_id: ServerId,
        user_ref: UserRef,
        update: ProfileUpdate,
        auth: Authorization,
    ) -> ApiResult<FullServerMembership> {
        let op = ServerOp::UpdateMemberProfile { user_ref, update };
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Membership(membership) => Ok(*membership),
            output => Err(unexpected(output)),
        }
    }

    /// Change a message profile of a server or DM channel.
    pub async fn update_profile(
        &self,
        owner: TextChannelOwner,
        profile_id: ProfileId,
        update: ProfileUpdate,
        auth: Authorization,
    ) -> ApiResult<FullProfile> {
        match owner {
            TextChannelOwner::Server(server_id) => {
                let op = ServerOp::UpdateProfile { profile_id, update };
                match self.server_op(server_id, op, auth).await? {
                    ServerOutput::Profile(profile) => Ok(profile),
                    output => Err(unexpected(output)),
                }
            }
            TextChannelOwner::DmChannel(dm_channel_id) => {
                let op = DmChannelOp::UpdateProfile { profile_id, update };
                match self.dm_channel_op(dm_channel_id, op, auth).await? {
                    DmChannelOutput::Profile(profile) => Ok(profile),
                    output => Err(unexpected(output)),
                }
            }
        }
    }

    pub async fn delete_membership(
        &self,
        server_id: ServerId,
        user_ref: UserRef,
        auth: Authorization,
    ) -> ApiResult<()> {
        let op = ServerOp::DeleteMembership(user_ref);
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Done => Ok(()),
            output => Err(unexpected(output)),
        }
    }

    pub async fn create_invite(
        &self,
        server_id: ServerId,
        new_invite: NewServerInvite,
        creator: UserRef,
        auth: Authorization,
    ) -> ApiResult<ServerInvite> {
        let op = ServerOp::CreateInvite {
            new_invite,
            creator,
        };
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Invite(invite) => Ok(*invite),
            output => Err(unexpected(output)),
        }
    }

    pub async fn update_invite(
        &self,
        server_id: ServerId,
        invite_code: String,
        update: ServerInviteUpdate,
        auth: Authorization,
    ) -> ApiResult<ServerInvite> {
        let op = ServerOp::UpdateInvite {
            invite_code,
            update,
        };
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Invite(invite) => Ok(*invite),
            output => Err(unexpected(output)),
        }
    }

    pub async fn revoke_invite(
        &self,
        server_id: ServerId,
        invite_code: String,
        auth: Authorization,
    ) -> ApiResult<ServerInvite> {
        let op = ServerOp::RevokeInvite(invite_code);
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Invite(invite) => Ok(*invite),
            output => Err(unexpected(output)),
        }
    }

    /// Keep a user or host out of a server. Returns the members it removed too.
    pub async fn create_ban(
        &self,
        server_id: ServerId,
        target: ServerBanTarget,
        creator: UserRef,
        auth: Authorization,
    ) -> ApiResult<(ServerBan, Vec<UserRef>)> {
        let op = ServerOp::CreateBan { target, creator };
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Ban(ban, removed) => Ok((*ban, removed)),
            output => Err(unexpected(output)),
        }
    }

    pub async fn delete_ban(
        &self,
        server_id: ServerId,
        target: ServerBanTarget,
        auth: Authorization,
    ) -> ApiResult<()> {
        let op = ServerOp::DeleteBan(target);
        match self.server_op(server_id, op, auth).await? {
            ServerOutput::Done => Ok(()),
            output => Err(unexpected(output)),
        }
    }

    /// Create a DM channel, already cached by its remote members' home hosts,
    /// with its members and the records of its remote members.
    pub async fn create_dm_channel(
        &self,
        dm_channel: DmChannel,
        members: Vec<(UserRef, DmChannelRole)>,
        remote_users: Vec<User>,
        auth: Authorization,
    ) -> ApiResult<DmChannel> {
        let dm_channel_id = dm_channel.id;
        let op = DmChannelOp::Create {
            dm_channel,
            members,
            remote_users,
        };
        match self
            .create_owner::<DmChannelActor>(dm_channel_id, op, auth)
            .await?
        {
            DmChannelOutput::DmChannel(dm_channel) => Ok(dm_channel),
            output => Err(unexpected(output)),
        }
    }

    pub async fn update_dm_channel(
        &self,
        dm_channel_id: DmChannelId,
        update: DmChannelUpdate,
        auth: Authorization,
    ) -> ApiResult<DmChannel> {
        let op = DmChannelOp::Update(update);
        match self.dm_channel_op(dm_channel_id, op, auth).await? {
            DmChannelOutput::DmChannel(dm_channel) => Ok(dm_channel),
            output => Err(unexpected(output)),
        }
    }

    /// Add a member to a DM channel. A remote user's record is stored along
    /// with the membership.
    pub async fn create_dm_membership(
        &self,
        dm_channel_id: DmChannelId,
        user_ref: UserRef,
        role: DmChannelRole,
        remote_user: Option<User>,
        auth: Authorization,
    ) -> ApiResult<FullDmChannelMembership> {
        let op = DmChannelOp::CreateMember {
            user_ref,
            role,
            remote_user,
        };
        match self.dm_channel_op(dm_channel_id, op, auth).await? {
            DmChannelOutput::Membership(membership) => Ok(*membership),
            output => Err(unexpected(output)),
        }
    }

    /// Correct what a user's home host cached for them, after adding them to a
    /// DM channel failed.
    pub async fn settle_dm_membership(
        &self,
        dm_channel_id: DmChannelId,
        user_ref: UserRef,
    ) -> ApiResult<()> {
        let op = DmChannelOp::SettleMember(user_ref);
        match self
            .dm_channel_op(dm_channel_id, op, Authorization::host())
            .await?
        {
            DmChannelOutput::Done => Ok(()),
            output => Err(unexpected(output)),
        }
    }

    pub async fn update_dm_membership(
        &self,
        dm_channel_id: DmChannelId,
        user_ref: UserRef,
        update: DmChannelMembershipUpdate,
        auth: Authorization,
    ) -> ApiResult<FullDmChannelMembership> {
        let op = DmChannelOp::UpdateMember { user_ref, update };
        match self.dm_channel_op(dm_channel_id, op, auth).await? {
            DmChannelOutput::Membership(membership) => Ok(*membership),
            output => Err(unexpected(output)),
        }
    }

    /// Remove a member from a DM channel, deleting it once nobody is left.
    pub async fn delete_dm_membership(
        &self,
        dm_channel_id: DmChannelId,
        user_ref: UserRef,
        auth: Authorization,
    ) -> ApiResult<()> {
        let op = DmChannelOp::DeleteMember(user_ref);
        match self.dm_channel_op(dm_channel_id, op, auth).await? {
            DmChannelOutput::Done => Ok(()),
            output => Err(unexpected(output)),
        }
    }

    pub async fn create_message(
        &self,
        text_channel_id: TextChannelId,
        new_message: NewMessage,
        auth: Authorization,
    ) -> ApiResult<Message> {
        let op = MessageOp::Create(new_message);
        self.message_op(text_channel_id, op, auth).await
    }

    pub async fn update_message(
        &self,
        text_channel_id: TextChannelId,
        message_id: MessageId,
        update: MessageUpdate,
        auth: Authorization,
    ) -> ApiResult<Message> {
        let op = MessageOp::Update { message_id, update };
        self.message_op(text_channel_id, op, auth).await
    }

    pub async fn delete_message(
        &self,
        text_channel_id: TextChannelId,
        message_id: MessageId,
        auth: Authorization,
    ) -> ApiResult<Message> {
        let op = MessageOp::Delete(message_id);
        self.message_op(text_channel_id, op, auth).await
    }

    /// Add or remove a user's reaction. Returns the message's reactions with
    /// the user's own.
    pub async fn set_reaction(
        &self,
        text_channel_id: TextChannelId,
        message_id: MessageId,
        change: ReactionChange,
        auth: Authorization,
    ) -> ApiResult<MessageReactions> {
        let op = ChannelOp::SetReaction { message_id, change };
        match self.channel_op(text_channel_id, op, auth).await? {
            ChannelOutput::Reactions(reactions) => Ok(reactions),
            output => Err(unexpected(output)),
        }
    }

    /// Create a home user, who can't log in without a first login.
    pub async fn create_user(
        &self,
        new_user: NewUser,
        first_login: Option<FirstLogin>,
        auth: Authorization,
    ) -> ApiResult<User> {
        let user_ref =
            UserRef::new(new_user.name.clone(), new_user.host.clone());
        let op = UserOp::Create {
            new_user,
            first_login,
        };
        match self.user_op(user_ref, op, auth).await? {
            UserOutput::User(user) => Ok(user),
            output => Err(unexpected(output)),
        }
    }

    pub async fn update_home_user(
        &self,
        user_ref: UserRef,
        update: UserUpdate,
        auth: Authorization,
    ) -> ApiResult<UserProfile> {
        let op = UserOp::UpdateHome(update);
        match self.user_op(user_ref, op, auth).await? {
            UserOutput::Profile(profile) => Ok(profile),
            output => Err(unexpected(output)),
        }
    }

    /// Move a server among those a home user is in. Returns them in their new
    /// order.
    pub async fn move_server(
        &self,
        user_ref: UserRef,
        server_ref: ServerRef,
        server_move: ServerMove,
        auth: Authorization,
    ) -> ApiResult<Vec<ServerRef>> {
        let op = UserOp::MoveServer {
            server_ref,
            server_move,
        };
        match self.user_op(user_ref, op, auth).await? {
            UserOutput::ServerOrder(server_refs) => Ok(server_refs),
            output => Err(unexpected(output)),
        }
    }

    /// Store a remote user as their home host changed them.
    pub async fn upsert_remote_user(
        &self,
        user: User,
        auth: Authorization,
    ) -> ApiResult<()> {
        let op = UserOp::UpsertRemote(user.clone());
        match self.user_op(user.into(), op, auth).await? {
            UserOutput::Done => Ok(()),
            output => Err(unexpected(output)),
        }
    }

    /// Delete a home user along with their memberships.
    pub async fn delete_home_user(
        &self,
        user_ref: UserRef,
        auth: Authorization,
    ) -> ApiResult<()> {
        match self.user_op(user_ref, UserOp::DeleteHome, auth).await? {
            UserOutput::Done => Ok(()),
            output => Err(unexpected(output)),
        }
    }

    /// Delete a remote user's account along with its memberships here.
    pub async fn delete_remote_user(
        &self,
        account: UserAccount,
        auth: Authorization,
    ) -> ApiResult<()> {
        // Unknown users are recorded as deleted too.
        let user_ref = account.user_ref.clone();
        let op = UserOp::DeleteRemote(account);
        match self.user_op(user_ref, op, auth).await? {
            UserOutput::Done => Ok(()),
            output => Err(unexpected(output)),
        }
    }

    /// Queue an operation on a text channel's actor that gives a message.
    async fn message_op(
        &self,
        text_channel_id: TextChannelId,
        op: MessageOp,
        auth: Authorization,
    ) -> ApiResult<Message> {
        let op = ChannelOp::Message(op);
        match self.channel_op(text_channel_id, op, auth).await? {
            ChannelOutput::Message(message) => Ok(message),
            output => Err(unexpected(output)),
        }
    }

    /// Queue an operation on a user's actor, starting it if needed.
    async fn user_op(
        &self,
        user_ref: UserRef,
        op: UserOp,
        auth: Authorization,
    ) -> ApiResult<UserOutput> {
        let mailbox = {
            let mut registry = self.registry.lock().await;
            match registry.users.get(&user_ref) {
                Some(mailbox) if !mailbox.is_closed() => mailbox.clone(),
                _ => {
                    let mailbox = user::spawn(self.clone(), user_ref.clone());
                    registry.users.insert(user_ref, mailbox.clone());
                    mailbox
                }
            }
        };
        send(mailbox, op, auth).await
    }

    /// Start a new owner's actor and create the owner with `op`. The actor
    /// exists before the owner does, so nothing can overtake the creation's
    /// updates. Nobody else knows the new ID yet.
    async fn create_owner<A: OwnerActor>(
        &self,
        id: A::Id,
        op: A::Op,
        auth: Authorization,
    ) -> ApiResult<A::Output> {
        let owner = A::owner(id);
        let entry = self.spawn_owner(owner, SharedState::default());
        self.registry
            .lock()
            .await
            .owners
            .insert(owner, entry.clone());
        send(owner_mailbox::<A>(entry)?, op, auth).await
    }

    async fn server_op(
        &self,
        server_id: ServerId,
        op: ServerOp,
        auth: Authorization,
    ) -> ApiResult<ServerOutput> {
        self.owner_op::<ServerActor>(server_id, op, auth).await
    }

    async fn dm_channel_op(
        &self,
        dm_channel_id: DmChannelId,
        op: DmChannelOp,
        auth: Authorization,
    ) -> ApiResult<DmChannelOutput> {
        self.owner_op::<DmChannelActor>(dm_channel_id, op, auth)
            .await
    }

    async fn owner_op<A: OwnerActor>(
        &self,
        id: A::Id,
        op: A::Op,
        auth: Authorization,
    ) -> ApiResult<A::Output> {
        let owner = A::owner(id);
        let entry = self.owner(owner).await?;
        let result = send(owner_mailbox::<A>(entry)?, op, auth).await;
        if matches!(result, Err(ApiError::Unavailable(_))) {
            // Unless it stopped because the owner is gone
            OwnerState::load(&self.ctx, owner).await?;
        }
        result
    }

    async fn channel_op(
        &self,
        text_channel_id: TextChannelId,
        op: ChannelOp,
        auth: Authorization,
    ) -> ApiResult<ChannelOutput> {
        let mailbox = self.channel(text_channel_id).await?;
        let result = send(mailbox, op, auth).await;
        if matches!(result, Err(ApiError::Unavailable(_))) {
            // Unless it stopped because the channel is gone
            queries::channels::get_owner_by_text_channel(
                &self.ctx.db_pool,
                text_channel_id,
            )
            .await?;
        }
        result
    }

    /// Get an owner's actor, starting it if needed.
    async fn owner(&self, owner: TextChannelOwner) -> ApiResult<OwnerEntry> {
        loop {
            let stopped = {
                let mut registry = self.registry.lock().await;
                match registry.owners.get(&owner) {
                    Some(entry) if !entry.mailbox.is_closed() => {
                        return Ok(entry.clone());
                    }
                    // An actor that panicked is replaced while holding the
                    // registry, and its channel actors keep its state.
                    Some(entry) => {
                        let state = entry.state.clone();
                        *state.write().await =
                            OwnerState::load(&self.ctx, owner).await?;
                        let entry = self.spawn_owner(owner, state);
                        registry.owners.insert(owner, entry.clone());
                        return Ok(entry);
                    }
                    None => registry.stopped_owners,
                }
            };
            // Loaded without holding the registry, so that unknown IDs and
            // slow loads never hold up other lookups. Only an owner's actors
            // change it, so what was loaded is still current unless an actor
            // started and then stopped meanwhile.
            let loaded = OwnerState::load(&self.ctx, owner).await?;
            let mut registry = self.registry.lock().await;
            match registry.owners.get(&owner) {
                Some(entry) if !entry.mailbox.is_closed() => {
                    return Ok(entry.clone());
                }
                None if registry.stopped_owners == stopped => {
                    let entry =
                        self.spawn_owner(owner, Arc::new(RwLock::new(loaded)));
                    registry.owners.insert(owner, entry.clone());
                    return Ok(entry);
                }
                _ => {}
            }
        }
    }

    /// Get a text channel's actor, starting it if needed.
    async fn channel(
        &self,
        text_channel_id: TextChannelId,
    ) -> ApiResult<ChannelMailbox> {
        if let Some(mailbox) =
            self.registry.lock().await.channels.get(&text_channel_id)
            && !mailbox.is_closed()
        {
            return Ok(mailbox.clone());
        }
        // Only needed to start the actor, and looked up without holding the
        // registry. A text channel never moves to another owner.
        let owner = queries::channels::get_owner_by_text_channel(
            &self.ctx.db_pool,
            text_channel_id,
        )
        .await?;
        let state = self.owner(owner).await?.state;
        // Checked without holding the registry, which a busy owner operation
        // would otherwise hold up for every other actor. A channel deleted
        // right after this check gets an actor that answers `NotFound` and
        // leaves the registry.
        if !state.read().await.text_channels.contains(&text_channel_id) {
            return Err(ApiError::NotFound);
        }
        let mut registry = self.registry.lock().await;
        if let Some(mailbox) = registry.channels.get(&text_channel_id)
            && !mailbox.is_closed()
        {
            return Ok(mailbox.clone());
        }
        let mailbox = channel::spawn(
            self.ctx.clone(),
            self.registry.clone(),
            owner,
            text_channel_id,
            state,
        );
        registry.channels.insert(text_channel_id, mailbox.clone());
        Ok(mailbox)
    }

    fn spawn_owner(
        &self,
        owner: TextChannelOwner,
        state: SharedState,
    ) -> OwnerEntry {
        let (ctx, registry) = (self.ctx.clone(), self.registry.clone());
        let mailbox = match owner {
            TextChannelOwner::Server(server_id) => {
                OwnerMailbox::Server(spawn_owner::<ServerActor>(
                    ctx,
                    registry,
                    server_id,
                    state.clone(),
                ))
            }
            TextChannelOwner::DmChannel(dm_channel_id) => {
                OwnerMailbox::DmChannel(spawn_owner::<DmChannelActor>(
                    ctx,
                    registry,
                    dm_channel_id,
                    state.clone(),
                ))
            }
        };
        OwnerEntry { mailbox, state }
    }
}

/// Queue an operation and wait for its result. The mailbox is dropped once the
/// operation is queued, which user actors rely on to tell when they are idle.
async fn send<Op, Output>(
    mailbox: mpsc::Sender<Envelope<Op, Output>>,
    op: Op,
    auth: Authorization,
) -> ApiResult<Output> {
    let (reply, result) = oneshot::channel();
    // Owner and channel actors stop once their owner or channel is gone, and
    // also when an owner's state can no longer be trusted, until later
    // operations start new ones.
    mailbox
        .send(Envelope { op, auth, reply })
        .await
        .map_err(|_| stopped())?;
    drop(mailbox);
    // Later requests from the same connection may now be read.
    crate::admission::admit();
    result
        .await
        .map_err(|_| ApiError::Internal("Actor stopped unexpectedly".into()))?
}

/// What an actor that stopped answers, until a new one is started.
fn stopped() -> ApiError {
    ApiError::Unavailable("The actor stopped".into())
}

fn owner_mailbox<A: OwnerActor>(
    entry: OwnerEntry,
) -> ApiResult<OwnerSender<A>> {
    A::mailbox(&entry.mailbox).ok_or_else(|| unexpected(entry.mailbox))
}

fn unexpected(output: impl std::fmt::Debug) -> ApiError {
    ApiError::Internal(format!("Unexpected actor output: {output:?}"))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use async_trait::async_trait;
    use futures_util::future::join_all;
    use runelink_types::{
        asset::{Asset, AssetId},
        cached_state::CachedUser,
        capability::{Capability, NegotiatedCapabilities, preferred_version},
        channel::{NewServerChannel, ServerChannelContent, ServerChannelKind},
        invite::{
            MULTI_USE_INVITE_LIFETIME, SINGLE_USE_INVITE_LIFETIME, Timestamp,
        },
        message::MessageIdempotencyKey,
        read_position::{MessagePosition, ReadPosition},
        server::{ServerRole, ServerVisibility},
        ws::ClientWsEnvelope,
    };
    use time::{OffsetDateTime, format_description::well_known::Rfc3339};

    use super::*;
    use crate::{auth::Requirement, bearer_auth::ClientAuth};

    /// None of the tests have messages with files.
    #[derive(Debug)]
    struct NoFiles;

    #[async_trait]
    impl AssetStorage for NoFiles {
        async fn store(&self, _: &Asset, _: &Path) -> ApiResult<()> {
            unimplemented!()
        }

        async fn size(&self, _: AssetId) -> ApiResult<Option<u64>> {
            unimplemented!()
        }

        async fn delete(&self, _: AssetId) -> ApiResult<()> {
            unimplemented!()
        }

        fn sign_urls(
            &self,
            _: Vec<Asset>,
            _: Option<&UserRef>,
            _: bool,
        ) -> SignedUrls {
            unimplemented!()
        }
    }

    struct Fixture {
        actors: Actors,
        pool: Arc<DbPool>,
        user_ref: UserRef,
        updates: mpsc::UnboundedReceiver<ClientWsEnvelope>,
    }

    /// Unlike the query tests, actors commit their own transactions, so this
    /// creates a uniquely named user and deletes everything it made at the end.
    async fn fixture() -> Fixture {
        let url = std::env::var("DATABASE_URL")
            .expect("Set DATABASE_URL to a migrated test database");
        let pool = Arc::new(DbPool::connect(&url).await.unwrap());
        let mut config = HostConfig::for_test(url);
        // Small enough for tests to reach.
        config.max_group_dm_members = 3;
        let user_ref = UserRef::new(
            format!("actors-test-{}", ServerId::new().as_uuid().simple()),
            config.public_host().clone(),
        );
        sqlx::query(
            "INSERT INTO users (name, host, role) VALUES ($1, $2, 'user')",
        )
        .bind(&user_ref.name)
        .bind(&user_ref.host)
        .execute(&*pool)
        .await
        .unwrap();

        let clients = ClientWsManager::new(crate::presence::Presence::new().0);
        let (sender, updates) = mpsc::unbounded_channel();
        let capabilities: NegotiatedCapabilities = [
            Capability::ServersEvents,
            Capability::ChannelsEvents,
            Capability::MembershipsEvents,
            Capability::MessagesEvents,
            Capability::UsersEvents,
            Capability::DmChannelsEvents,
            Capability::DmMembershipsEvents,
            Capability::ReadPositionsEvents,
            Capability::ThreadsEvents,
        ]
        .into_iter()
        .map(|capability| {
            let version = preferred_version(
                crate::capabilities::client_websocket,
                &capability,
            )
            .unwrap();
            (capability, version)
        })
        .collect();
        let conn_id = clients.register_connection(sender, capabilities).await;
        clients
            .authenticate_connection(
                conn_id,
                ClientAuth::for_test(user_ref.clone()),
            )
            .await;

        let actors = Actors::new(ActorCtx::new(
            pool.clone(),
            Arc::new(config),
            Arc::new(NoFiles),
            clients,
            FederationWsManager::new(),
        ));
        Fixture {
            actors,
            pool,
            user_ref,
            updates,
        }
    }

    fn new_server(
        visibility: ServerVisibility,
        default_channels: bool,
    ) -> NewServer {
        NewServer {
            title: "actors test".into(),
            description: None,
            visibility,
            discoverable: None,
            default_channels,
        }
    }

    impl Fixture {
        fn received(&mut self) -> Vec<ClientWsUpdate> {
            std::iter::from_fn(|| self.updates.try_recv().ok())
                .filter_map(|envelope| match envelope {
                    ClientWsEnvelope::Update { update, .. } => Some(update),
                    _ => None,
                })
                .collect()
        }

        async fn text_channel(
            &self,
            server_id: ServerId,
            title: &str,
        ) -> (ServerChannelId, TextChannelId) {
            let channel = self
                .actors
                .create_channel(
                    server_id,
                    NewServerChannel {
                        kind: ServerChannelKind::Text,
                        title: title.into(),
                        description: None,
                        metadata: None,
                        parent_channel_id: None,
                    },
                    Authorization::host(),
                )
                .await
                .unwrap();
            let ServerChannelContent::Text { text_channel_id } =
                channel.content
            else {
                panic!("expected a text channel");
            };
            (channel.id, text_channel_id)
        }

        fn message(&self, body: String) -> NewMessage {
            NewMessage {
                author: self.user_ref.clone(),
                body,
                reply_to: None,
                metadata: None,
                attachments: Vec::new(),
                idempotency_key: None,
                profile_id: None,
                displayed_created_at: None,
            }
        }

        /// Another local user, removed by `cleanup_user`.
        async fn other_user(&self, label: &str) -> UserRef {
            let user_ref = UserRef::new(
                format!("{}-{label}", self.user_ref.name),
                self.user_ref.host.clone(),
            );
            sqlx::query(
                "INSERT INTO users (name, host, role) VALUES ($1, $2, 'user')",
            )
            .bind(&user_ref.name)
            .bind(&user_ref.host)
            .execute(&*self.pool)
            .await
            .unwrap();
            user_ref
        }

        async fn invite(
            &self,
            server_id: ServerId,
            user_ref: Option<&UserRef>,
        ) -> ServerInvite {
            let new_invite = NewServerInvite {
                user_ref: user_ref.cloned(),
                ..Default::default()
            };
            self.actors
                .create_invite(
                    server_id,
                    new_invite,
                    self.user_ref.clone(),
                    Authorization::host(),
                )
                .await
                .unwrap()
        }

        /// An account on another host, which this one has no record of.
        fn remote_user(&self, label: &str, created_at: OffsetDateTime) -> User {
            User {
                name: format!("{}-{label}", self.user_ref.name),
                host: Host::parse("remote.example").unwrap(),
                display_name: None,
                role: runelink_types::user::UserRole::User,
                created_at,
                updated_at: created_at,
                synced_at: None,
            }
        }

        async fn cleanup_user(&self, user_ref: &UserRef) {
            for query in [
                "DELETE FROM users WHERE name = $1 AND host = $2",
                "DELETE FROM deleted_users WHERE name = $1 AND host = $2",
            ] {
                sqlx::query(query)
                    .bind(&user_ref.name)
                    .bind(&user_ref.host)
                    .execute(&*self.pool)
                    .await
                    .unwrap();
            }
        }

        async fn cleanup(self) {
            self.cleanup_user(&self.user_ref).await;
        }
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn updates_follow_commit_order_around_server_operations() {
        let mut f = fixture().await;
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Public, false),
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let (doomed, doomed_text) = f.text_channel(server.id, "doomed").await;
        let (_, kept_text) = f.text_channel(server.id, "kept").await;
        // The creator hears about the server before their own membership.
        assert!(matches!(
            f.received().as_slice(),
            [
                ClientWsUpdate::ServerUpserted(_),
                ClientWsUpdate::MembershipUpserted(_),
                ClientWsUpdate::ChannelUpserted(_),
                ClientWsUpdate::ChannelUpserted(_),
            ]
        ));

        // Messages race a deletion of one of their channels.
        let sends = (0..40).map(|index| {
            let text_channel_id = if index % 2 == 0 {
                doomed_text
            } else {
                kept_text
            };
            f.actors.create_message(
                text_channel_id,
                f.message(format!("message {index}")),
                Authorization::host(),
            )
        });
        let (sent, deleted) = tokio::join!(
            join_all(sends),
            f.actors
                .delete_channel(server.id, doomed, Authorization::host()),
        );
        deleted.unwrap();
        for (index, result) in sent.iter().enumerate() {
            match result {
                Ok(_) => {}
                Err(ApiError::NotFound) => assert_eq!(index % 2, 0),
                Err(error) => panic!("message {index} failed: {error:?}"),
            }
        }

        let received = f.received();
        let deleted_at = received
            .iter()
            .position(|update| {
                matches!(update, ClientWsUpdate::ChannelDeleted { channel_id, .. } if *channel_id == doomed)
            })
            .expect("channel deletion was fanned out");
        let mut last_created = HashMap::new();
        for (position, update) in received.iter().enumerate() {
            let ClientWsUpdate::MessageUpserted(message) = update else {
                continue;
            };
            if message.text_channel_id == doomed_text {
                assert!(
                    position < deleted_at,
                    "message after its channel was deleted"
                );
            }
            // Updates arrive in commit order within each channel.
            let last = last_created
                .insert(message.text_channel_id, message.created_at);
            assert!(last.is_none_or(|last| last <= message.created_at));
        }
        let delivered = received
            .iter()
            .filter(|update| {
                matches!(update, ClientWsUpdate::MessageUpserted(_))
            })
            .count();
        assert_eq!(
            delivered,
            sent.iter().filter(|result| result.is_ok()).count()
        );

        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        assert!(matches!(
            f.actors
                .create_message(
                    kept_text,
                    f.message("late".into()),
                    Authorization::host(),
                )
                .await,
            Err(ApiError::NotFound)
        ));
        let registry = f.actors.registry.lock().await;
        assert!(registry.owners.is_empty() && registry.channels.is_empty());
        drop(registry);
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn documents_are_saved_unless_they_changed() {
        let mut f = fixture().await;
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Private, false),
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let channel = f
            .actors
            .create_channel(
                server.id,
                NewServerChannel {
                    kind: ServerChannelKind::Document,
                    title: "readme".into(),
                    description: None,
                    metadata: None,
                    parent_channel_id: None,
                },
                Authorization::host(),
            )
            .await
            .unwrap();
        f.received();
        let pool = f.pool.clone();
        let get = || queries::channels::get_document(&*pool, channel.id);
        let actors = f.actors.clone();
        let update = |body: &str, expected_updated_at| {
            actors.update_document(
                server.id,
                channel.id,
                DocumentUpdate {
                    expected_updated_at,
                    body: body.into(),
                },
                Authorization::host(),
            )
        };
        let empty = get().await.unwrap();
        assert_eq!(empty.body, "");

        let saved = update("one", empty.updated_at).await.unwrap();
        assert_eq!(saved.body, "one");
        assert!(saved.updated_at > empty.updated_at);
        assert_eq!(get().await.unwrap(), saved);
        // Clients hear about it from the channel
        let received = f.received();
        let [ClientWsUpdate::ChannelUpserted(heard)] = received.as_slice()
        else {
            panic!("expected one update: {received:?}");
        };
        assert!(heard.updated_at > channel.updated_at);

        // Changing the channel doesn't get in the way of saving
        f.actors
            .update_channel(
                server.id,
                channel.id,
                ServerChannelUpdate {
                    expected_updated_at: heard.updated_at,
                    title: Some("notes".into()),
                    description: None,
                    metadata: None,
                },
                Authorization::host(),
            )
            .await
            .unwrap();
        let saved = update("two", saved.updated_at).await.unwrap();

        // Saving over a change that wasn't seen is refused, unless it is the
        // same one, as when a save is retried
        let stale = update("three", empty.updated_at).await;
        assert!(matches!(stale, Err(ApiError::Conflict(_))), "{stale:?}");
        let retried = update("two", empty.updated_at).await.unwrap();
        assert_eq!(retried, saved);
        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn actors_check_authorization_against_their_own_state() {
        let mut f = fixture().await;
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Public, true),
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        // The default channel is usable right away.
        let received = f.received();
        let [
            ClientWsUpdate::ServerUpserted(_),
            ClientWsUpdate::MembershipUpserted(_),
            ClientWsUpdate::ChannelUpserted(channel),
        ] = received.as_slice()
        else {
            panic!("expected the default channel");
        };
        assert_eq!(channel.title, "general");
        let ServerChannelContent::Text { text_channel_id } = channel.content
        else {
            panic!("expected a text channel");
        };
        let as_member = || {
            Authorization::for_test_user(
                f.user_ref.clone(),
                Requirement::Poster(f.user_ref.clone()),
            )
        };
        f.actors
            .create_message(
                text_channel_id,
                f.message("member".into()),
                as_member(),
            )
            .await
            .unwrap();

        // A member can't post as someone else
        let someone_else =
            UserRef::new("someone-else".into(), f.user_ref.host.clone());
        let impostor = Authorization::for_test_user(
            f.user_ref.clone(),
            Requirement::Poster(someone_else),
        );
        let result = f
            .actors
            .create_message(
                text_channel_id,
                f.message("impostor".into()),
                impostor,
            )
            .await;
        assert!(matches!(result, Err(ApiError::Forbidden(_))), "{result:?}");

        // Only members hear that a channel is a forum
        let forum = f
            .actors
            .create_channel(
                server.id,
                NewServerChannel {
                    kind: ServerChannelKind::Forum,
                    title: "forum".into(),
                    description: None,
                    metadata: None,
                    parent_channel_id: None,
                },
                Authorization::host(),
            )
            .await
            .unwrap();
        let ServerChannelContent::Forum {
            text_channel_id: forum_text,
        } = forum.content
        else {
            panic!("expected a forum");
        };
        let result = f
            .actors
            .create_message(forum_text, f.message("post".into()), as_member())
            .await;
        assert!(matches!(result, Err(ApiError::BadRequest(_))), "{result:?}");
        f.actors
            .delete_membership(
                server.id,
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        for text_channel_id in [text_channel_id, forum_text] {
            let result = f
                .actors
                .create_message(
                    text_channel_id,
                    f.message("former member".into()),
                    as_member(),
                )
                .await;
            assert!(
                matches!(result, Err(ApiError::Forbidden(_))),
                "{result:?}"
            );
        }

        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn idempotency_keys_are_used_once_per_host() {
        let mut f = fixture().await;
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Public, false),
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let (_, first_text) = f.text_channel(server.id, "first").await;
        let (_, second_text) = f.text_channel(server.id, "second").await;
        let key = MessageIdempotencyKey::new();
        let author = f.user_ref.clone();
        let keyed = |body: &str, key| NewMessage {
            author: author.clone(),
            body: body.into(),
            reply_to: None,
            metadata: None,
            attachments: Vec::new(),
            idempotency_key: Some(key),
            profile_id: None,
            displayed_created_at: None,
        };
        let sent = f
            .actors
            .create_message(
                first_text,
                keyed("sent", key),
                Authorization::host(),
            )
            .await
            .unwrap();
        f.received();

        // A retry fails with the original, even in another text channel or
        // after the original was deleted.
        for text_channel_id in [first_text, second_text] {
            let retry = f
                .actors
                .create_message(
                    text_channel_id,
                    keyed("retry", key),
                    Authorization::host(),
                )
                .await;
            assert!(
                matches!(&retry, Err(ApiError::DuplicateMessage(message_ref)) if *message_ref == sent.to_ref()),
                "{retry:?}"
            );
        }
        f.actors
            .delete_message(first_text, sent.id, Authorization::host())
            .await
            .unwrap();
        f.received();
        let retry = f
            .actors
            .create_message(
                first_text,
                keyed("retry", key),
                Authorization::host(),
            )
            .await;
        assert!(
            matches!(retry, Err(ApiError::DuplicateMessage(_))),
            "{retry:?}"
        );

        // Concurrent creates in different channel actors send one message.
        let racing = MessageIdempotencyKey::new();
        let (first, second) = tokio::join!(
            f.actors.create_message(
                first_text,
                keyed("racing", racing),
                Authorization::host()
            ),
            f.actors.create_message(
                second_text,
                keyed("racing", racing),
                Authorization::host()
            ),
        );
        let (sent, duplicate) = match (first, second) {
            (Ok(sent), duplicate) | (duplicate, Ok(sent)) => (sent, duplicate),
            results => panic!("expected one message: {results:?}"),
        };
        assert!(
            matches!(&duplicate, Err(ApiError::DuplicateMessage(message_ref)) if *message_ref == sent.to_ref()),
            "{duplicate:?}"
        );
        assert_eq!(f.received().len(), 1);

        // Another author's message doesn't reveal the original.
        let other = f.other_user("other").await;
        let result = f
            .actors
            .create_message(
                first_text,
                NewMessage {
                    author: other.clone(),
                    ..keyed("other", key)
                },
                Authorization::host(),
            )
            .await;
        assert!(matches!(result, Err(ApiError::Conflict(_))), "{result:?}");
        assert!(f.received().is_empty());

        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        f.cleanup_user(&other).await;
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn new_members_start_at_the_latest_messages() {
        let mut f = fixture().await;
        let owner = f.other_user("owner").await;
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Public, false),
                owner.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let (_, text_channel_id) = f.text_channel(server.id, "general").await;
        f.text_channel(server.id, "empty").await;
        let mut message = f.message("hello".into());
        message.author = owner.clone();
        let message = f
            .actors
            .create_message(text_channel_id, message, Authorization::host())
            .await
            .unwrap();
        let (user_ref, server_ref) = (f.user_ref.clone(), server.to_ref());
        let join = || NewServerMembership {
            user_ref: user_ref.clone(),
            server_ref: server_ref.clone(),
            invite_code: None,
        };
        f.actors
            .create_membership(join(), None, false, Authorization::host())
            .await
            .unwrap();
        // Only the channel with a message gets a position.
        let expected = vec![ReadPosition::new(
            f.actors.ctx.config.local_ref(text_channel_id),
            Some(MessagePosition {
                id: message.id,
                created_at: message.created_at,
            }),
        )];
        assert_eq!(
            queries::read_positions::get_by_user(
                &*f.pool,
                f.actors.ctx.config.public_host(),
                &f.user_ref,
                queries::read_positions::PositionScope::All,
            )
            .await
            .unwrap(),
            expected
        );
        let received = f.received();
        assert!(
            matches!(
                received.as_slice(),
                [
                    ClientWsUpdate::MembershipUpserted(_),
                    ClientWsUpdate::ReadPositionsUpdated(positions),
                ] if *positions == expected
            ),
            "{received:#?}"
        );
        // A role change isn't a new start.
        let actors = f.actors.clone();
        let update = |user_ref: &UserRef, role| {
            actors.update_membership(
                server.id,
                user_ref.clone(),
                ServerMembershipUpdate { role },
                Authorization::host(),
            )
        };
        let updated = update(&f.user_ref, ServerRole::Admin).await.unwrap();
        assert_eq!(updated.role, ServerRole::Admin);
        assert!(matches!(
            f.received().as_slice(),
            [ClientWsUpdate::MembershipUpserted(_)]
        ));

        // Joining again keeps the role, and changing the role of someone who
        // isn't a member doesn't add them.
        let result = f
            .actors
            .create_membership(join(), None, false, Authorization::host())
            .await;
        assert!(matches!(result, Err(ApiError::Conflict(_))), "{result:?}");
        assert_eq!(
            queries::memberships::find_role(&*f.pool, server.id, &f.user_ref)
                .await
                .unwrap(),
            Some(ServerRole::Admin)
        );
        let outsider = UserRef::new("outsider".into(), f.user_ref.host.clone());
        let result = update(&outsider, ServerRole::Member).await;
        assert!(matches!(result, Err(ApiError::NotFound)), "{result:?}");
        assert!(f.received().is_empty());

        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        f.cleanup_user(&owner).await;
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn private_servers_take_an_invite_to_join() {
        let f = fixture().await;
        let owner = f.other_user("owner").await;
        let guests = [
            f.other_user("a").await,
            f.other_user("b").await,
            f.other_user("c").await,
        ];
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Private, false),
                owner.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        assert!(!server.discoverable);
        let join = async |user_ref: &UserRef, code: Option<&str>| {
            let new_membership = NewServerMembership {
                user_ref: user_ref.clone(),
                server_ref: server.to_ref(),
                invite_code: code.map(Into::into),
            };
            f.actors
                .create_membership(
                    new_membership,
                    None,
                    false,
                    Authorization::host(),
                )
                .await
        };
        let leave = async |user_ref: &UserRef| {
            f.actors
                .delete_membership(
                    server.id,
                    user_ref.clone(),
                    Authorization::host(),
                )
                .await
                .unwrap();
        };
        let invite = async |new_invite: NewServerInvite| {
            f.actors
                .create_invite(
                    server.id,
                    new_invite,
                    owner.clone(),
                    Authorization::host(),
                )
                .await
        };
        let set_expiry = async |code: &str, expires_at| {
            f.actors
                .update_invite(
                    server.id,
                    code.into(),
                    ServerInviteUpdate { expires_at },
                    Authorization::host(),
                )
                .await
        };
        let refused = |result: ApiResult<FullServerMembership>| {
            assert!(matches!(result, Err(ApiError::NotFound)), "{result:?}");
        };
        let [a, b, c] = &guests;
        refused(join(a, None).await);
        refused(join(a, Some("wrong")).await);
        refused(join(a, Some("\0")).await);

        // For one user, once.
        let for_a = invite(NewServerInvite {
            user_ref: Some(a.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(
            for_a.expires_at.unwrap() - for_a.created_at,
            SINGLE_USE_INVITE_LIFETIME
        );
        refused(join(b, Some(&for_a.code)).await);
        let joined = join(a, Some(&for_a.code)).await.unwrap();
        assert_eq!(joined.role, ServerRole::Member);
        leave(a).await;
        refused(join(a, Some(&for_a.code)).await);
        assert!(set_expiry(&for_a.code, None).await.is_err());

        // Which they can use without its code.
        invite(NewServerInvite {
            user_ref: Some(b.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
        refused(join(a, None).await);
        join(b, None).await.unwrap();
        // Leaving revokes one they didn't use.
        let unused = invite(NewServerInvite {
            user_ref: Some(b.clone()),
            ..Default::default()
        })
        .await
        .unwrap();
        leave(b).await;
        refused(join(b, None).await);
        refused(join(b, Some(&unused.code)).await);

        // For the first two people, however fast they are.
        let for_two = invite(NewServerInvite {
            max_uses: Some(2),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(
            for_two.expires_at.unwrap() - for_two.created_at,
            MULTI_USE_INVITE_LIFETIME
        );
        let joined =
            join_all(guests.iter().map(|user| join(user, Some(&for_two.code))))
                .await;
        assert_eq!(joined.iter().filter(|result| result.is_ok()).count(), 2);
        for (user_ref, result) in guests.iter().zip(&joined) {
            if result.is_ok() {
                leave(user_ref).await;
            }
        }

        // For anyone until it expires, which can be undone, or is revoked,
        // which can't.
        let open = invite(NewServerInvite {
            expires_at: Some(None),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(open.expires_at, None);
        refused(join(a, None).await);
        join(a, Some(&open.code)).await.unwrap();
        set_expiry(&open.code, Some(open.created_at)).await.unwrap();
        refused(join(b, Some(&open.code)).await);
        set_expiry(&open.code, None).await.unwrap();
        join(b, Some(&open.code)).await.unwrap();
        // The database can't store or give back these, which are in the years
        // 10000 and -1 in UTC
        for expires_at in
            ["9999-12-31T23:59:59-23:59", "0000-01-01T00:00:00+23:59"]
        {
            let expires_at = OffsetDateTime::parse(expires_at, &Rfc3339);
            let expires_at = expires_at.unwrap();
            let result = invite(NewServerInvite {
                expires_at: Some(Some(Timestamp(expires_at))),
                ..Default::default()
            });
            assert!(matches!(result.await, Err(ApiError::BadRequest(_))));
            let result = set_expiry(&open.code, Some(expires_at)).await;
            assert!(matches!(result, Err(ApiError::BadRequest(_))));
        }
        for _ in 0..2 {
            f.actors
                .revoke_invite(
                    server.id,
                    open.code.clone(),
                    Authorization::host(),
                )
                .await
                .unwrap();
        }
        refused(join(c, Some(&open.code)).await);
        assert!(set_expiry(&open.code, None).await.is_err());

        for (user_ref, max_uses) in [(None, Some(0)), (Some(a), Some(2))] {
            let new_invite = NewServerInvite {
                user_ref: user_ref.cloned(),
                max_uses,
                expires_at: None,
            };
            assert!(invite(new_invite).await.is_err());
        }

        // Everything stays on record.
        let mut invites =
            queries::invites::get(&*f.pool, server.id, None, None)
                .await
                .unwrap();
        invites.reverse();
        let users = invites.iter().map(|invite| {
            invite.uses.iter().map(|u| &u.user_ref).collect::<Vec<_>>()
        });
        let users: Vec<_> = users.collect();
        assert_eq!(users[0], [a]);
        assert_eq!(users[1], [b]);
        assert!(users[2].is_empty());
        assert_eq!(users[3].len(), 2);
        assert_eq!(users[4], [a, b]);
        assert!(
            invites
                .iter()
                .all(|invite| { invite.is_spent() && invite.creator == owner })
        );

        // Once public, the server takes no invite.
        let update = ServerUpdate {
            title: None,
            description: None,
            visibility: Some(ServerVisibility::Public),
            discoverable: None,
            expected_updated_at: server.updated_at,
        };
        let updated = f
            .actors
            .update_server(server.id, update, Authorization::host())
            .await
            .unwrap();
        assert!(updated.discoverable);
        join(c, None).await.unwrap();

        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        for user_ref in guests.iter().chain([&owner]) {
            f.cleanup_user(user_ref).await;
        }
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn bans_remove_members_and_keep_them_out() {
        let mut f = fixture().await;
        let owner = f.other_user("owner").await;
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Public, false),
                owner.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let join = async |by_host_admin| {
            let new_membership = NewServerMembership {
                user_ref: f.user_ref.clone(),
                server_ref: server.to_ref(),
                invite_code: None,
            };
            f.actors
                .create_membership(
                    new_membership,
                    None,
                    by_host_admin,
                    Authorization::host(),
                )
                .await
        };
        let ban = async |target: &ServerBanTarget| {
            f.actors
                .create_ban(
                    server.id,
                    target.clone(),
                    owner.clone(),
                    Authorization::host(),
                )
                .await
        };
        let user = ServerBanTarget {
            host: f.user_ref.host.clone(),
            user_name: Some(f.user_ref.name.clone()),
        };
        join(false).await.unwrap();
        let (_, removed) = ban(&user).await.unwrap();
        assert_eq!(removed, [f.user_ref.clone()]);
        assert!(matches!(ban(&user).await, Err(ApiError::Conflict(_))));
        for by_host_admin in [false, true] {
            let result = join(by_host_admin).await;
            assert!(
                matches!(result, Err(ApiError::Forbidden(_))),
                "{result:?}"
            );
        }
        // Neither the creator nor their own host.
        for user_name in [Some(owner.name.clone()), None] {
            let own = ServerBanTarget {
                host: owner.host.clone(),
                user_name,
            };
            assert!(ban(&own).await.is_err());
        }
        let unnamed = ServerBanTarget {
            host: Host::parse("banned.example.com").unwrap(),
            user_name: Some(String::new()),
        };
        assert!(matches!(ban(&unnamed).await, Err(ApiError::BadRequest(_))));
        // Another host's ban doesn't affect this one.
        let other_host = ServerBanTarget {
            host: Host::parse("banned.example.com").unwrap(),
            user_name: None,
        };
        ban(&other_host).await.unwrap();
        let unban = async |target: &ServerBanTarget| {
            f.actors
                .delete_ban(server.id, target.clone(), Authorization::host())
                .await
        };
        unban(&user).await.unwrap();
        assert!(matches!(unban(&user).await, Err(ApiError::NotFound)));
        join(false).await.unwrap();
        let bans = queries::bans::get_by_server(&*f.pool, server.id)
            .await
            .unwrap();
        assert_eq!(bans.len(), 1);
        assert_eq!(bans[0].target, other_host);
        assert!(matches!(
            f.received().as_slice(),
            [
                ClientWsUpdate::MembershipUpserted(_),
                ClientWsUpdate::MembershipDeleted { .. },
                ClientWsUpdate::MembershipUpserted(_),
            ]
        ));

        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        f.cleanup_user(&owner).await;
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn deleting_a_reply_shows_the_original_only_to_members() {
        let f = fixture().await;
        let owner = f.other_user("owner").await;
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Private, false),
                owner.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let (_, text_channel_id) = f.text_channel(server.id, "general").await;
        let send = async |reply_to| {
            let mut message = f.message("message".into());
            message.reply_to = reply_to;
            f.actors
                .create_message(text_channel_id, message, Authorization::host())
                .await
                .unwrap()
        };
        let original = send(None).await;
        // The owner is a member, and the author isn't
        for (user_ref, sees_original) in [(&owner, true), (&f.user_ref, false)]
        {
            let reply = send(Some(original.id)).await;
            let auth = Authorization::for_test_user(
                user_ref.clone(),
                Requirement::User(user_ref.clone()),
            );
            let deleted = f
                .actors
                .delete_message(text_channel_id, reply.id, auth)
                .await
                .unwrap();
            assert!(deleted.content.body().is_none());
            assert_eq!(deleted.reply_preview.is_some(), sees_original);
        }

        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        f.cleanup_user(&owner).await;
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn users_keep_their_newest_display_name() {
        let mut f = fixture().await;
        let update = async |f: &Fixture, name: Option<&str>| {
            let update = UserUpdate {
                display_name: Some(name.map(Into::into)),
                ..Default::default()
            };
            let auth = Authorization::host();
            f.actors
                .update_home_user(f.user_ref.clone(), update, auth)
                .await
                .map(|profile| profile.user)
        };
        let named = update(&f, Some(" Alice K ")).await.unwrap();
        assert_eq!(named.display_name.as_deref(), Some("Alice K"));
        assert!(update(&f, Some(" ")).await.is_err());
        let cleared = update(&f, None).await.unwrap();
        assert_eq!(cleared.display_name, None);
        assert!(cleared.updated_at > named.updated_at);

        // A peer that learns of the changes out of order keeps the newest.
        for user in [&cleared, &named] {
            f.actors
                .upsert_remote_user(user.clone(), Authorization::host())
                .await
                .unwrap();
        }
        let stored =
            queries::users::get_by_ref(&*f.pool, f.user_ref.clone()).await;
        assert_eq!(stored.unwrap().display_name, None);
        // Clients aren't told of the older one either.
        let names = f.received().into_iter().map(|update| match update {
            ClientWsUpdate::UserUpserted(user) => user.display_name,
            update => panic!("unexpected update: {update:?}"),
        });
        assert_eq!(
            names.collect::<Vec<_>>(),
            [Some("Alice K".to_string()), None, None]
        );
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn only_managers_log_in_to_linked_accounts_and_cant_be_deleted_first()
    {
        let f = fixture().await;
        let manager = f.user_ref.clone();
        let bot =
            UserRef::new(format!("{}-bot", manager.name), manager.host.clone());
        f.actors
            .create_user(
                NewUser {
                    name: bot.name.clone(),
                    host: bot.host.clone(),
                    display_name: None,
                    role: runelink_types::user::UserRole::User,
                },
                Some(FirstLogin::Manager {
                    name: manager.name.clone(),
                }),
                Authorization::host(),
            )
            .await
            .unwrap();
        let can_log_in = async |manager: &UserRef, user_ref| {
            queries::logins::get_manager_login(&f.pool, user_ref, &manager.name)
                .await
                .is_ok()
        };
        assert!(can_log_in(&manager, &bot).await);
        assert!(!can_log_in(&bot, &manager).await);
        assert!(!can_log_in(&bot, &bot).await);

        // Only those whose manager can still log in can lose their password.
        for (user_ref, deletable) in [(&bot, true), (&manager, false)] {
            let password =
                queries::logins::insert_password(&*f.pool, user_ref, "hash")
                    .await
                    .unwrap();
            let deleted =
                queries::logins::delete(&f.pool, user_ref, password.id).await;
            assert_eq!(deleted.unwrap().is_some(), deletable);
        }

        let delete = async |user_ref: &UserRef| {
            f.actors
                .delete_home_user(user_ref.clone(), Authorization::host())
                .await
        };
        let refused = delete(&manager).await;
        assert!(matches!(refused, Err(ApiError::Conflict(_))), "{refused:?}");
        delete(&bot).await.unwrap();
        delete(&manager).await.unwrap();

        sqlx::query("DELETE FROM deleted_users WHERE name = $1")
            .bind(&bot.name)
            .execute(&*f.pool)
            .await
            .unwrap();
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn deleting_a_user_removes_their_memberships_first() {
        let mut f = fixture().await;
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Public, false),
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        f.actors
            .delete_home_user(f.user_ref.clone(), Authorization::host())
            .await
            .unwrap();
        assert!(matches!(
            f.received().as_slice(),
            [
                ClientWsUpdate::ServerUpserted(_),
                ClientWsUpdate::MembershipUpserted(_),
                ClientWsUpdate::MembershipDeleted { .. },
                ClientWsUpdate::UserDeleted { .. },
            ]
        ));
        let registry = f.actors.registry.lock().await;
        let state = registry.owners[&TextChannelOwner::Server(server.id)]
            .state
            .read()
            .await;
        assert!(state.members.is_empty());
        drop(state);
        drop(registry);
        // The name stays reserved.
        let recreated = f
            .actors
            .create_user(
                NewUser {
                    name: f.user_ref.name.clone(),
                    host: f.user_ref.host.clone(),
                    display_name: None,
                    role: runelink_types::user::UserRole::User,
                },
                None,
                Authorization::host(),
            )
            .await;
        assert!(
            matches!(recreated, Err(ApiError::Conflict(_))),
            "{recreated:?}"
        );

        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn deleting_a_user_deletes_their_unused_invites() {
        let f = fixture().await;
        let home_user = f.other_user("home").await;
        // Invited without this host ever having seen them.
        let remote_account = f.remote_user("remote", db::now());
        let remote_user = remote_account.as_ref();
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Private, false),
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        // Used, so it stays as the record of how they joined.
        let used = f.invite(server.id, Some(&home_user)).await;
        f.actors
            .create_membership(
                NewServerMembership {
                    user_ref: home_user.clone(),
                    server_ref: server.to_ref(),
                    invite_code: None,
                },
                None,
                false,
                Authorization::host(),
            )
            .await
            .unwrap();
        f.invite(server.id, Some(&home_user)).await;
        let for_remote = f.invite(server.id, Some(&remote_user)).await;
        let open = f.invite(server.id, None).await;
        let codes = async || {
            let invites =
                queries::invites::get(&*f.pool, server.id, None, None)
                    .await
                    .unwrap();
            invites
                .into_iter()
                .rev()
                .map(|invite| invite.code)
                .collect::<Vec<_>>()
        };

        f.actors
            .delete_home_user(home_user.clone(), Authorization::host())
            .await
            .unwrap();
        assert_eq!(
            codes().await,
            [used.code.as_str(), &for_remote.code, &open.code]
        );
        f.actors
            .delete_remote_user(remote_account.into(), Authorization::host())
            .await
            .unwrap();
        assert_eq!(codes().await, [used.code.as_str(), &open.code]);

        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        for user_ref in [&home_user, &remote_user] {
            f.cleanup_user(user_ref).await;
        }
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn invites_are_not_for_whoever_takes_the_name_later() {
        let f = fixture().await;
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Private, false),
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        // A user whose account was created some time after now.
        let user = |label: &str, created_after| {
            f.remote_user(label, db::now() + created_after)
        };
        let join = async |user: &User, code: Option<&str>| {
            f.actors
                .create_membership(
                    NewServerMembership {
                        user_ref: user.as_ref(),
                        server_ref: server.to_ref(),
                        invite_code: code.map(Into::into),
                    },
                    Some(user.clone()),
                    false,
                    Authorization::host(),
                )
                .await
        };

        // Who took the name as soon as they could.
        let later = user("later", crate::auth_service::NAME_REUSE_DELAY);
        let for_earlier = f.invite(server.id, Some(&later.as_ref())).await;
        for code in [None, Some(for_earlier.code.as_str())] {
            let result = join(&later, code).await;
            assert!(matches!(result, Err(ApiError::NotFound)), "{result:?}");
        }
        // An invite for anyone still works.
        let open = f.invite(server.id, None).await;
        join(&later, Some(&open.code)).await.unwrap();

        // Whose home host's clock is ahead.
        let ahead = user("ahead", time::Duration::minutes(20));
        f.invite(server.id, Some(&ahead.as_ref())).await;
        join(&ahead, None).await.unwrap();

        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        for user in [&later, &ahead] {
            f.cleanup_user(&user.as_ref()).await;
        }
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn accounts_never_take_over_what_an_earlier_one_with_the_name_had() {
        let mut f = fixture().await;
        let earlier =
            f.remote_user("user", db::now() - time::Duration::days(1));
        let user_ref = earlier.as_ref();
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Public, false),
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let join = async |user: &User| {
            let new_membership = NewServerMembership {
                user_ref: user.as_ref(),
                server_ref: server.to_ref(),
                invite_code: None,
            };
            f.actors
                .create_membership(
                    new_membership,
                    Some(user.clone()),
                    false,
                    Authorization::host(),
                )
                .await
                .unwrap()
        };
        join(&earlier).await;
        f.actors
            .update_membership(
                server.id,
                user_ref.clone(),
                ServerMembershipUpdate {
                    role: ServerRole::Admin,
                },
                Authorization::host(),
            )
            .await
            .unwrap();
        let now = db::now();
        let dm_channel = DmChannel {
            id: DmChannelId::new(),
            host: f.user_ref.host.clone(),
            content: runelink_types::dm_channel::DmChannelContent::Group {
                title: None,
            },
            text_channel_id: TextChannelId::new(),
            created_at: now,
            updated_at: now,
        };
        f.actors
            .create_dm_channel(
                dm_channel.clone(),
                vec![
                    (f.user_ref.clone(), DmChannelRole::Admin),
                    (user_ref.clone(), DmChannelRole::Member),
                ],
                vec![earlier.clone()],
                Authorization::host(),
            )
            .await
            .unwrap();
        f.invite(server.id, Some(&user_ref)).await;
        let roles = async || {
            let server_role =
                queries::memberships::find_role(&*f.pool, server.id, &user_ref);
            let dm_role = queries::dm_channels::find_role(
                &*f.pool,
                dm_channel.id,
                &user_ref,
            );
            (server_role.await.unwrap(), dm_role.await.unwrap())
        };
        let before = (Some(ServerRole::Admin), Some(DmChannelRole::Member));

        // Storing a new account's record doesn't make it that one's.
        let current = User {
            display_name: Some("Current".into()),
            created_at: now,
            updated_at: now,
            ..earlier.clone()
        };
        f.actors
            .upsert_remote_user(current.clone(), Authorization::host())
            .await
            .unwrap();
        let stored = queries::users::get_by_ref(&*f.pool, user_ref.clone());
        assert_eq!(stored.await.unwrap().created_at, earlier.created_at);

        assert_eq!(roles().await, before);

        let delete_earlier = async || {
            f.actors
                .delete_remote_user(
                    earlier.clone().into(),
                    Authorization::host(),
                )
                .await
                .unwrap();
        };
        while f.updates.try_recv().is_ok() {}
        delete_earlier().await;
        assert_eq!(roles().await, (None, None));
        let invites = async || {
            queries::invites::get(&*f.pool, server.id, None, None)
                .await
                .unwrap()
        };
        assert!(invites().await.is_empty());
        // A request in flight can't bring the deleted account back.
        let refused = f
            .actors
            .upsert_remote_user(earlier.clone(), Authorization::host())
            .await;
        assert!(matches!(refused, Err(ApiError::Conflict(_))), "{refused:?}");

        // The new account isn't kept out, and keeps what it gets even if the
        // earlier one's deletion is only heard of now.
        assert_eq!(join(&current).await.role, ServerRole::Member);
        f.invite(server.id, Some(&user_ref)).await;
        delete_earlier().await;
        assert_eq!(roles().await, (Some(ServerRole::Member), None));
        assert_eq!(invites().await.len(), 1);
        assert!(matches!(
            f.received().as_slice(),
            [
                ClientWsUpdate::MembershipDeleted { .. },
                ClientWsUpdate::DmMembershipDeleted { .. },
                ClientWsUpdate::UserDeleted { .. },
                ClientWsUpdate::MembershipUpserted(_),
            ]
        ));

        f.actors
            .delete_remote_user(current.into(), Authorization::host())
            .await
            .unwrap();
        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        // Its last member's leaving deletes the DM channel.
        f.actors
            .delete_dm_membership(
                dm_channel.id,
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        f.cleanup_user(&user_ref).await;
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn accounts_are_only_known_as_deleted_from_their_deletion() {
        let f = fixture().await;
        let user_ref = f.other_user("deleted").await;
        let account: UserAccount =
            queries::users::get_by_ref(&*f.pool, user_ref.clone())
                .await
                .unwrap()
                .into();
        let deleted = async |created_at| {
            // The second one is only missing, as from a replaced database.
            let accounts = [&user_ref.name, "missing"].map(|name| CachedUser {
                name: name.into(),
                created_at,
                updated_at: created_at,
            });
            queries::users::get_deleted(&*f.pool, &user_ref.host, &accounts)
                .await
                .unwrap()
        };
        let created_at = account.created_at;
        assert_eq!(deleted(created_at).await, []);
        f.actors
            .delete_home_user(user_ref.clone(), Authorization::host())
            .await
            .unwrap();
        assert_eq!(deleted(created_at).await, [account]);
        assert_eq!(deleted(db::now()).await, []);
        f.cleanup_user(&user_ref).await;
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn channel_actors_that_see_a_panicked_server_stop_for_good() {
        let f = fixture().await;
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Public, false),
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let (_, text_channel_id) = f.text_channel(server.id, "general").await;
        let old_channel = f.actors.channel(text_channel_id).await.unwrap();

        // Leave the state as a panic in the server actor would, holding the
        // registry so that the channel actor stops before it is reloaded.
        let registry = f.actors.registry.lock().await;
        let state = registry.owners[&TextChannelOwner::Server(server.id)]
            .state
            .clone();
        let live = std::mem::replace(
            &mut *state.write().await,
            OwnerState {
                stopped: true,
                ..Default::default()
            },
        );
        let queue = |body: &str| {
            let (reply, result) = oneshot::channel();
            old_channel
                .try_send(Envelope {
                    op: ChannelOp::Message(MessageOp::Create(
                        f.message(body.into()),
                    )),
                    auth: Authorization::host(),
                    reply,
                })
                .unwrap();
            result
        };
        let refused = queue("refused");
        let queued = queue("queued");
        assert!(matches!(
            refused.await.unwrap(),
            Err(ApiError::Unavailable(_))
        ));
        *state.write().await = live;
        drop(registry);

        // What it had queued is refused even though the state is back, while
        // a new actor takes over the channel.
        assert!(matches!(
            queued.await.unwrap(),
            Err(ApiError::Unavailable(_))
        ));
        f.actors
            .create_message(
                text_channel_id,
                f.message("new actor".into()),
                Authorization::host(),
            )
            .await
            .unwrap();

        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        f.cleanup().await;
    }

    #[tokio::test]
    async fn a_panic_while_holding_the_state_marks_it_stopped() {
        let state = SharedState::default();
        let text_channel_id = TextChannelId::new();
        state.write().await.text_channels.insert(text_channel_id);

        // Released normally, the state is left as it is.
        drop(StopOnPanic(state.write().await));
        {
            let state = state.read().await;
            assert!(!state.stopped);
            assert!(state.text_channels.contains(&text_channel_id));
        }

        // Held across an await, like the actor holds it, so that it is
        // dropped along with the panicked task.
        let held = state.clone();
        let task = tokio::spawn(async move {
            let _state = StopOnPanic(held.write().await);
            tokio::task::yield_now().await;
            panic!("panic while holding the state");
        });
        assert!(task.await.unwrap_err().is_panic());
        let state = state.read().await;
        assert!(state.stopped);
        assert!(state.text_channels.is_empty());
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn group_dm_channels_keep_an_admin_until_their_last_member_leaves() {
        let mut f = fixture().await;
        let other = f.other_user("other").await;
        let now = time::OffsetDateTime::now_utc();
        let dm_channel = DmChannel {
            id: DmChannelId::new(),
            host: f.user_ref.host.clone(),
            content: runelink_types::dm_channel::DmChannelContent::Group {
                title: None,
            },
            text_channel_id: TextChannelId::new(),
            created_at: now,
            updated_at: now,
        };
        let owner = TextChannelOwner::DmChannel(dm_channel.id);
        f.actors
            .create_dm_channel(
                dm_channel.clone(),
                vec![
                    (f.user_ref.clone(), DmChannelRole::Admin),
                    (other.clone(), DmChannelRole::Member),
                ],
                Vec::new(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let as_member = |user_ref: &UserRef| {
            Authorization::for_test_user(
                user_ref.clone(),
                Requirement::DmChannelMember(dm_channel.to_ref()),
            )
        };
        let message = f
            .actors
            .create_message(
                dm_channel.text_channel_id,
                f.message("member".into()),
                as_member(&f.user_ref),
            )
            .await
            .unwrap();

        // Non-members can't leave, and host admins can't delete messages.
        let outsider = f.other_user("outsider").await;
        sqlx::query("UPDATE users SET role = 'admin' WHERE name = $1")
            .bind(&outsider.name)
            .execute(&*f.pool)
            .await
            .unwrap();
        let result = f
            .actors
            .delete_dm_membership(
                dm_channel.id,
                outsider.clone(),
                Authorization::for_test_user(
                    outsider.clone(),
                    crate::ops::dm_channels::auth::delete_base(
                        dm_channel.to_ref(),
                        outsider.clone(),
                    ),
                ),
            )
            .await;
        assert!(matches!(result, Err(ApiError::NotFound)), "{result:?}");
        let location = queries::messages::get_location(
            &f.pool,
            &dm_channel.host,
            message.id,
        )
        .await
        .unwrap();
        let delete = crate::ops::messages::auth::delete_local(&location);
        let result = f
            .actors
            .delete_message(
                dm_channel.text_channel_id,
                message.id,
                Authorization::for_test_user(outsider.clone(), delete),
            )
            .await;
        assert!(matches!(result, Err(ApiError::NotFound)), "{result:?}");

        // The only admin leaves, so the remaining member becomes one.
        f.actors
            .delete_dm_membership(
                dm_channel.id,
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        assert!(matches!(
            f.received().as_slice(),
            [
                ClientWsUpdate::DmChannelUpserted(_),
                ClientWsUpdate::MessageUpserted(_),
                ClientWsUpdate::DmMembershipDeleted { .. },
                ClientWsUpdate::DmMembershipUpserted(membership),
            ] if membership.user.as_ref() == other
                && membership.role == DmChannelRole::Admin
        ));
        let result = f
            .actors
            .create_message(
                dm_channel.text_channel_id,
                f.message("former member".into()),
                as_member(&f.user_ref),
            )
            .await;
        assert!(matches!(result, Err(ApiError::NotFound)), "{result:?}");

        // The last member leaves, which deletes the DM channel.
        f.actors
            .delete_dm_membership(
                dm_channel.id,
                other.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        assert!(!f.actors.registry.lock().await.owners.contains_key(&owner));
        assert!(matches!(
            queries::dm_channels::get_by_id(
                &*f.pool,
                &dm_channel.host,
                dm_channel.id
            )
            .await,
            Err(ApiError::NotFound)
        ));
        f.cleanup_user(&other).await;
        f.cleanup_user(&outsider).await;
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn group_dm_channel_memberships_check_roles_and_the_member_limit() {
        let f = fixture().await;
        let [ben, cat, dan] = [
            f.other_user("ben").await,
            f.other_user("cat").await,
            f.other_user("dan").await,
        ];
        let now = crate::db::now();
        let dm_channel = DmChannel {
            id: DmChannelId::new(),
            host: f.user_ref.host.clone(),
            content: runelink_types::dm_channel::DmChannelContent::Group {
                title: None,
            },
            text_channel_id: TextChannelId::new(),
            created_at: now,
            updated_at: now,
        };
        f.actors
            .create_dm_channel(
                dm_channel.clone(),
                vec![
                    (f.user_ref.clone(), DmChannelRole::Admin),
                    (ben.clone(), DmChannelRole::Member),
                ],
                Vec::new(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let add = |user_ref: &UserRef, added_by: &UserRef| {
            f.actors.create_dm_membership(
                dm_channel.id,
                user_ref.clone(),
                DmChannelRole::Member,
                None,
                Authorization::for_test_user(
                    added_by.clone(),
                    Requirement::DmChannelMember(dm_channel.to_ref()),
                ),
            )
        };
        let update = |user_ref: &UserRef, role, updated_by: &UserRef| {
            f.actors.update_dm_membership(
                dm_channel.id,
                user_ref.clone(),
                DmChannelMembershipUpdate { role },
                Authorization::for_test_user(
                    updated_by.clone(),
                    Requirement::DmChannelAdmin(dm_channel.to_ref()),
                ),
            )
        };

        // The only admin can't be demoted, not even by themselves.
        let result =
            update(&f.user_ref, DmChannelRole::Member, &f.user_ref).await;
        assert!(matches!(result, Err(ApiError::BadRequest(_))), "{result:?}");

        // Members add members, up to the host's limit.
        add(&cat, &ben).await.unwrap();
        let result = add(&f.user_ref, &ben).await;
        assert!(matches!(result, Err(ApiError::Conflict(_))), "{result:?}");
        let result = add(&dan, &ben).await;
        assert!(matches!(result, Err(ApiError::BadRequest(_))), "{result:?}");
        // Changing the role of someone who isn't a member doesn't add them.
        let result = update(&dan, DmChannelRole::Member, &f.user_ref).await;
        assert!(matches!(result, Err(ApiError::NotFound)), "{result:?}");

        queries::dm_channels::delete(&*f.pool, dm_channel.id)
            .await
            .unwrap();
        for user_ref in [&ben, &cat, &dan] {
            f.cleanup_user(user_ref).await;
        }
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn settling_a_dm_membership_tells_the_user_whether_they_have_one() {
        let mut f = fixture().await;
        let other = f.other_user("other").await;
        let now = crate::db::now();
        let dm_channel = DmChannel {
            id: DmChannelId::new(),
            host: f.user_ref.host.clone(),
            content: runelink_types::dm_channel::DmChannelContent::Group {
                title: None,
            },
            text_channel_id: TextChannelId::new(),
            created_at: now,
            updated_at: now,
        };
        f.actors
            .create_dm_channel(
                dm_channel.clone(),
                vec![
                    (f.user_ref.clone(), DmChannelRole::Admin),
                    (other.clone(), DmChannelRole::Member),
                ],
                Vec::new(),
                Authorization::host(),
            )
            .await
            .unwrap();
        f.received();

        // Newer than what their home host may have cached, and sent to no
        // other member.
        for user_ref in [&f.user_ref, &other] {
            f.actors
                .settle_dm_membership(dm_channel.id, user_ref.clone())
                .await
                .unwrap();
        }
        assert!(matches!(
            f.received().as_slice(),
            [ClientWsUpdate::DmMembershipUpserted(membership)]
                if membership.user.as_ref() == f.user_ref
                    && membership.role == DmChannelRole::Admin
                    && membership.updated_at > now
        ));

        f.actors
            .delete_dm_membership(
                dm_channel.id,
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        f.received();
        f.actors
            .settle_dm_membership(dm_channel.id, f.user_ref.clone())
            .await
            .unwrap();
        assert!(matches!(
            f.received().as_slice(),
            [ClientWsUpdate::DmMembershipDeleted { user_ref, .. }]
                if *user_ref == f.user_ref
        ));

        queries::dm_channels::delete(&*f.pool, dm_channel.id)
            .await
            .unwrap();
        f.cleanup_user(&other).await;
        f.cleanup().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn new_messages_reopen_archived_threads() {
        let mut f = fixture().await;
        let server = f
            .actors
            .create_server(
                new_server(ServerVisibility::Public, false),
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let (channel_id, text_channel_id) =
            f.text_channel(server.id, "parent").await;
        let starter = f
            .actors
            .create_message(
                text_channel_id,
                f.message("starter".into()),
                Authorization::host(),
            )
            .await
            .unwrap();
        let created = f
            .actors
            .create_thread(
                server.id,
                channel_id,
                NewServerThread {
                    starter_message_id: Some(starter.id),
                    starter_message: None,
                    title: None,
                    metadata: None,
                    first_message: None,
                },
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let archived = f
            .actors
            .update_thread(
                server.id,
                created.thread.id,
                ServerThreadUpdate {
                    expected_updated_at: created.thread.updated_at,
                    title: None,
                    metadata: None,
                    archived: Some(true),
                },
                Authorization::host(),
            )
            .await
            .unwrap();
        assert!(archived.is_archived());
        f.received();
        let thread_text = created.thread.text_channel_id;

        // A message that fails leaves it archived, and no one is told.
        let failed = f
            .actors
            .create_message(
                thread_text,
                NewMessage {
                    reply_to: Some(MessageId::new()),
                    ..f.message("fails".into())
                },
                Authorization::host(),
            )
            .await;
        assert!(matches!(failed, Err(ApiError::BadRequest(_))));
        let host = f.user_ref.host.clone();
        let outsider = UserRef::new("outsider".into(), host.clone());
        let refused = f
            .actors
            .create_message(
                thread_text,
                f.message("refused".into()),
                Authorization::for_test_user(
                    outsider.clone(),
                    Requirement::Poster(outsider),
                ),
            )
            .await;
        assert!(matches!(refused, Err(ApiError::Forbidden(_))));
        assert!(f.received().is_empty());
        let thread =
            queries::threads::get_by_id(&*f.pool, &host, created.thread.id)
                .await
                .unwrap();
        assert!(thread.is_archived());

        // Clients hear that it reopened before they get the message, and
        // only once.
        for body in ["reopens", "follows"] {
            f.actors
                .create_message(
                    thread_text,
                    f.message(body.into()),
                    Authorization::host(),
                )
                .await
                .unwrap();
        }
        let received = f.received();
        let [
            ClientWsUpdate::ThreadUpserted(reopened),
            ClientWsUpdate::MessageUpserted(first),
            ClientWsUpdate::MessageUpserted(second),
        ] = received.as_slice()
        else {
            panic!("unexpected updates: {received:?}");
        };
        assert!(!reopened.is_archived());
        assert!(reopened.updated_at > archived.updated_at);
        assert_eq!(reopened.message_count, 0);
        assert_eq!(
            (first.text_channel_id, second.text_channel_id),
            (thread_text, thread_text)
        );

        // Reopening races edits of the starter message, and the thread
        // clients hear about never has an older starter than its edits.
        let mut thread = reopened.clone();
        let mut starter = starter;
        let mut received = Vec::new();
        for round in 0..10 {
            f.actors
                .update_thread(
                    server.id,
                    thread.id,
                    ServerThreadUpdate {
                        expected_updated_at: thread.updated_at,
                        title: None,
                        metadata: None,
                        archived: Some(true),
                    },
                    Authorization::host(),
                )
                .await
                .unwrap();
            let (edited, sent) = tokio::join!(
                f.actors.update_message(
                    text_channel_id,
                    starter.id,
                    MessageUpdate {
                        body: Some(format!("starter {round}")),
                        metadata: None,
                        attachments: None,
                        expected_updated_at: starter.updated_at,
                    },
                    Authorization::host(),
                ),
                f.actors.create_message(
                    thread_text,
                    f.message(format!("reopens {round}")),
                    Authorization::host(),
                ),
            );
            starter = edited.unwrap();
            sent.unwrap();
            received.extend(f.received());
            thread = received
                .iter()
                .rev()
                .find_map(|update| match update {
                    ClientWsUpdate::ThreadUpserted(thread) => {
                        Some(thread.clone())
                    }
                    _ => None,
                })
                .unwrap();
        }
        let mut starter_body = "starter".to_owned();
        for update in &received {
            match update {
                ClientWsUpdate::MessageUpserted(message)
                    if message.id == starter.id =>
                {
                    starter_body = message.content.body().unwrap().to_owned();
                }
                ClientWsUpdate::ThreadUpserted(thread) => {
                    let preview = thread.starter_preview.as_ref().unwrap();
                    assert_eq!(
                        preview.content.body(),
                        Some(starter_body.as_str())
                    );
                }
                _ => {}
            }
        }

        f.actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        f.cleanup().await;
    }
}
