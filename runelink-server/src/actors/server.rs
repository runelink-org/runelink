//! The server actor: the server itself, its channel tree, and its memberships.

use rand::distr::SampleString;
use runelink_types::{
    ban::{ServerBan, ServerBanTarget},
    channel::{
        NewServerChannel, ServerChannel, ServerChannelContent, ServerChannelId,
        ServerChannelKind, ServerChannelMove, ServerChannelUpdate,
        TextChannelId, TextChannelOwner,
    },
    document::{Document, DocumentUpdate},
    host::Host,
    invite::{
        MULTI_USE_INVITE_LIFETIME, NewServerInvite, SINGLE_USE_INVITE_LIFETIME,
        ServerInvite, ServerInviteUpdate,
    },
    message::{Message, MessageId, NewMessage},
    profile::{FullProfile, ProfileId, ProfileUpdate},
    server::{
        FullServerMembership, NewServer, NewServerMembership, Server, ServerId,
        ServerMembershipUpdate, ServerRef, ServerRole, ServerUpdate,
        ServerVisibility,
    },
    thread::{
        CreatedServerThread, NewServerThread, ServerThread, ServerThreadId,
        ServerThreadUpdate,
    },
    user::{User, UserRef},
    ws::{ClientWsUpdate, FederationWsUpdate},
};
use sqlx::{PgConnection, Postgres, Transaction};
use time::OffsetDateTime;

use super::{
    ActorCtx, Change, Outcome, OwnerActor, OwnerMailbox, OwnerSender,
    OwnerState, Role, Update, begin_checked, channel, check_displayed,
    message_upserted, profile_upserted, thread_upserted,
};
use crate::{
    auth::Authorization,
    channel_tree, db,
    error::{ApiError, ApiResult},
    queries::{self, memberships::get_full_membership},
};

/// Long enough that codes can't be guessed.
const INVITE_CODE_LENGTH: usize = 22;

#[derive(Debug)]
pub(super) enum ServerOp {
    Create {
        new_server: NewServer,
        creator: UserRef,
    },
    Update(ServerUpdate),
    Delete,
    CreateChannel(NewServerChannel),
    UpdateChannel {
        channel_id: ServerChannelId,
        update: ServerChannelUpdate,
    },
    UpdateDocument {
        channel_id: ServerChannelId,
        update: DocumentUpdate,
    },
    MoveChannel {
        channel_id: ServerChannelId,
        channel_move: ServerChannelMove,
    },
    DeleteChannel(ServerChannelId),
    CreateMembership {
        new_membership: NewServerMembership,
        remote_user: Option<User>,
        /// Whether a host admin adds them, which takes no invite.
        by_host_admin: bool,
    },
    UpdateMembership {
        user_ref: UserRef,
        update: ServerMembershipUpdate,
    },
    /// Change what a member shows in place of their account's profile.
    UpdateMemberProfile {
        user_ref: UserRef,
        update: ProfileUpdate,
    },
    DeleteMembership(UserRef),
    /// Change a message profile.
    UpdateProfile {
        profile_id: ProfileId,
        update: ProfileUpdate,
    },
    CreateInvite {
        new_invite: NewServerInvite,
        creator: UserRef,
    },
    UpdateInvite {
        invite_code: String,
        update: ServerInviteUpdate,
    },
    RevokeInvite(String),
    /// Keep a user or host out, removing the members it covers.
    CreateBan {
        target: ServerBanTarget,
        creator: UserRef,
    },
    DeleteBan(ServerBanTarget),
    CreateThread {
        channel_id: ServerChannelId,
        new_thread: Box<NewServerThread>,
        creator: UserRef,
    },
    UpdateThread {
        thread_id: ServerThreadId,
        update: ServerThreadUpdate,
    },
    DeleteThread(ServerThreadId),
}

#[derive(Debug)]
pub(super) enum ServerOutput {
    Server(Server),
    Channel(ServerChannel),
    Channels(Vec<ServerChannel>),
    Document(Document),
    Membership(Box<FullServerMembership>),
    Profile(FullProfile),
    Invite(Box<ServerInvite>),
    /// And the members it removed.
    Ban(Box<ServerBan>, Vec<UserRef>),
    CreatedThread(Box<CreatedServerThread>),
    Thread(Box<ServerThread>),
    Done,
}

pub(super) struct ServerActor;

impl OwnerActor for ServerActor {
    type Id = ServerId;
    type Op = ServerOp;
    type Output = ServerOutput;

    fn owner(server_id: ServerId) -> TextChannelOwner {
        TextChannelOwner::Server(server_id)
    }

    fn mailbox(mailbox: &OwnerMailbox) -> Option<OwnerSender<Self>> {
        match mailbox {
            OwnerMailbox::Server(mailbox) => Some(mailbox.clone()),
            _ => None,
        }
    }

    fn creates(op: &ServerOp) -> bool {
        matches!(op, ServerOp::Create { .. })
    }

    async fn execute(
        ctx: &ActorCtx,
        server_id: ServerId,
        state: &OwnerState,
        op: ServerOp,
        auth: Authorization,
    ) -> ApiResult<(Transaction<'static, Postgres>, Outcome<ServerOutput>)>
    {
        let owner = TextChannelOwner::Server(server_id);
        let mut tx = begin_checked(ctx, owner, state, &auth).await?;
        let outcome = apply(ctx, server_id, state, &mut tx, op).await?;
        Ok((tx, outcome))
    }
}

async fn apply(
    ctx: &ActorCtx,
    server_id: ServerId,
    state: &OwnerState,
    conn: &mut PgConnection,
    op: ServerOp,
) -> ApiResult<Outcome<ServerOutput>> {
    let host = ctx.config.public_host();
    match op {
        ServerOp::Create {
            new_server,
            creator,
        } => create(ctx, server_id, conn, new_server, creator).await,

        ServerOp::Update(update) => {
            let server =
                queries::servers::update(conn, &ctx.config, server_id, &update)
                    .await?;
            Ok(Outcome::new(
                ServerOutput::Server(server.clone()),
                server_upserted(server),
            ))
        }

        ServerOp::Delete => {
            queries::servers::delete(conn, server_id).await?;
            let server_ref = ServerRef::new(host.clone(), server_id);
            Ok(Outcome::new(
                ServerOutput::Done,
                Update {
                    client: ClientWsUpdate::ServerDeleted {
                        server_ref: server_ref.clone(),
                    },
                    federation: FederationWsUpdate::ServerDeleted {
                        server_ref,
                    },
                },
            )
            .with_change(Change::Delete))
        }

        ServerOp::CreateChannel(new_channel) => {
            if let Some(parent_id) = new_channel.parent_channel_id {
                let parent =
                    queries::channels::get_by_id(&mut *conn, host, parent_id)
                        .await
                        .map_err(|error| match error {
                            ApiError::NotFound => ApiError::BadRequest(
                                "Parent channel not found in specified server"
                                    .into(),
                            ),
                            error => error,
                        })?;
                channel_tree::check_parent(server_id, &parent)?;
            }
            let channel =
                queries::channels::insert(conn, host, server_id, &new_channel)
                    .await?;
            let mut outcome = Outcome::new(
                ServerOutput::Channel(channel.clone()),
                channel_upserted(channel.clone()),
            );
            match channel.content {
                ServerChannelContent::Text { text_channel_id } => {
                    outcome = outcome
                        .with_change(Change::AddTextChannel(text_channel_id));
                }
                ServerChannelContent::Forum { text_channel_id } => {
                    outcome = outcome.with_change(Change::AddForumTextChannel(
                        text_channel_id,
                    ));
                }
                ServerChannelContent::Category
                | ServerChannelContent::Document => {}
            }
            Ok(outcome)
        }

        ServerOp::UpdateChannel { channel_id, update } => {
            let channel = queries::channels::update(
                conn, host, server_id, channel_id, &update,
            )
            .await?;
            Ok(Outcome::new(
                ServerOutput::Channel(channel.clone()),
                channel_upserted(channel),
            ))
        }

        ServerOp::UpdateDocument { channel_id, update } => {
            let (document, channel) = queries::channels::update_document(
                conn, host, server_id, channel_id, &update,
            )
            .await?;
            Ok(Outcome::new(
                ServerOutput::Document(document),
                channel_upserted(channel),
            ))
        }

        ServerOp::MoveChannel {
            channel_id,
            channel_move,
        } => {
            let channels =
                queries::channels::list(&mut *conn, host, Some(&[server_id]))
                    .await?;
            let planned =
                channel_tree::plan_move(&channels, channel_id, &channel_move)?;
            let changed =
                queries::channels::update_placements(conn, host, &planned)
                    .await?;
            let updates =
                changed.iter().cloned().map(channel_upserted).collect();
            Ok(Outcome {
                output: ServerOutput::Channels(changed),
                updates,
                user_updates: Vec::new(),
                changes: Vec::new(),
            })
        }

        ServerOp::DeleteChannel(channel_id) => {
            if queries::channels::has_children(
                &mut *conn, server_id, channel_id,
            )
            .await?
            {
                return Err(ApiError::BadRequest(
                    "Only empty categories can be deleted".into(),
                ));
            }
            // Its threads go with it.
            let thread_text_channels =
                queries::threads::get_text_channel_ids_by_channel(
                    &mut *conn, channel_id,
                )
                .await?;
            let text_channel_id =
                queries::channels::delete(conn, server_id, channel_id).await?;
            let mut outcome = Outcome::new(
                ServerOutput::Done,
                Update {
                    client: ClientWsUpdate::ChannelDeleted {
                        server_ref: ServerRef::new(host.clone(), server_id),
                        channel_id,
                    },
                    federation: FederationWsUpdate::ChannelDeleted {
                        server_ref: ServerRef::new(host.clone(), server_id),
                        channel_id,
                    },
                },
            );
            outcome.changes.extend(
                text_channel_id
                    .into_iter()
                    .chain(thread_text_channels)
                    .map(Change::RemoveTextChannel),
            );
            Ok(outcome)
        }

        ServerOp::CreateMembership {
            new_membership,
            remote_user,
            by_host_admin,
        } => {
            let user_ref = new_membership.user_ref;
            if let Some(role) = state.members.get(&user_ref) {
                if remote_user.is_none() {
                    return Err(ApiError::Conflict(format!(
                        "{user_ref} is already a member of the server"
                    )));
                }
                // Their home host may have missed the update about their
                // membership. Saving their role again makes this one newer
                // than any it had.
                queries::memberships::update_local(
                    &mut *conn,
                    server_id,
                    &user_ref,
                    (*role).into(),
                )
                .await?;
                let membership = get_full_membership(
                    conn,
                    &ctx.config,
                    server_id,
                    &user_ref,
                )
                .await?;
                return Ok(Outcome::unchanged(ServerOutput::Membership(
                    Box::new(membership.clone()),
                ))
                .with_user_update(user_ref, membership_upserted(membership)));
            }
            let server =
                queries::servers::get_by_id(&mut *conn, &ctx.config, server_id)
                    .await?;
            // Host admins see every server
            let refused = |reason: String| {
                if server.is_listed() || by_host_admin {
                    ApiError::Forbidden(reason)
                } else {
                    ApiError::NotFound
                }
            };
            if queries::bans::get_by_server(&mut *conn, server_id)
                .await?
                .iter()
                .any(|ban| ban.target.covers(&user_ref))
            {
                return Err(refused(format!(
                    "{user_ref} is banned from the server"
                )));
            }
            let needs_invite = server.visibility == ServerVisibility::Private
                && !by_host_admin;
            let no_invite =
                || refused("Joining this server takes a valid invite".into());
            let code = new_membership.invite_code.as_deref();
            // First, since other errors would tell that the server exists
            if needs_invite {
                let created_at = match &remote_user {
                    Some(user) => user.created_at,
                    None => {
                        queries::users::get_by_ref(&mut *conn, user_ref.clone())
                            .await?
                            .created_at
                    }
                };
                find_invite(&mut *conn, server_id, code, &user_ref, created_at)
                    .await?
                    .ok_or_else(no_invite)?;
            }
            if let Some(remote_user) = &remote_user {
                queries::users::upsert_remote(&mut *conn, remote_user).await?;
            }
            queries::memberships::insert_local(
                &mut *conn,
                server_id,
                &user_ref,
                ServerRole::Member,
            )
            .await?;
            // Again last, since deleting a user locks them before their
            // invites, so using one before the user is locked could deadlock.
            if needs_invite {
                let user =
                    queries::users::get_by_ref(&mut *conn, user_ref.clone())
                        .await?;
                let invite = find_invite(
                    &mut *conn,
                    server_id,
                    code,
                    &user_ref,
                    user.created_at,
                )
                .await?
                .ok_or_else(no_invite)?;
                queries::invites::insert_use(
                    &mut *conn,
                    &invite.code,
                    &user_ref,
                )
                .await?;
            }
            membership_outcome(ctx, conn, server_id, &user_ref)
                .await?
                .with_seeded_read_positions(
                    ctx,
                    conn,
                    TextChannelOwner::Server(server_id),
                    user_ref,
                )
                .await
        }

        ServerOp::UpdateMembership { user_ref, update } => {
            queries::memberships::update_local(
                &mut *conn,
                server_id,
                &user_ref,
                update.role,
            )
            .await?;
            membership_outcome(ctx, conn, server_id, &user_ref).await
        }

        ServerOp::UpdateMemberProfile { user_ref, update } => {
            // Saving their role again gives the membership a new version
            let role =
                *state.members.get(&user_ref).ok_or(ApiError::NotFound)?;
            queries::memberships::update_local(
                &mut *conn,
                server_id,
                &user_ref,
                role.into(),
            )
            .await?;
            queries::profiles::update_member(
                &mut *conn, server_id, &user_ref, &update,
            )
            .await?;
            membership_outcome(ctx, conn, server_id, &user_ref).await
        }

        ServerOp::UpdateProfile { profile_id, update } => {
            let owner = TextChannelOwner::Server(server_id);
            let profile =
                queries::profiles::update(conn, profile_id, &update).await?;
            Ok(Outcome::new(
                ServerOutput::Profile(profile.clone()),
                profile_upserted(host, owner, profile.profile),
            ))
        }

        ServerOp::DeleteMembership(user_ref) => {
            queries::memberships::delete_local(
                &mut *conn,
                server_id,
                user_ref.clone(),
            )
            .await?;
            Ok(Outcome::new(
                ServerOutput::Done,
                membership_deleted(host, server_id, user_ref.clone()),
            )
            .with_change(Change::RemoveMember(user_ref)))
        }

        ServerOp::CreateInvite {
            new_invite,
            creator,
        } => {
            let invite = new_server_invite(new_invite, creator)?;
            queries::invites::insert(&mut *conn, server_id, &invite).await?;
            Ok(Outcome::unchanged(ServerOutput::Invite(Box::new(invite))))
        }

        ServerOp::UpdateInvite {
            invite_code,
            update,
        } => {
            let mut invite = get_invite(conn, server_id, &invite_code).await?;
            if invite.is_spent() {
                return Err(ApiError::BadRequest(
                    "The invite was revoked or has no uses left".into(),
                ));
            }
            invite.expires_at =
                update.expires_at.map(db::storable_expiry).transpose()?;
            queries::invites::update_expiry(
                &mut *conn,
                &invite_code,
                invite.expires_at,
            )
            .await?;
            Ok(Outcome::unchanged(ServerOutput::Invite(Box::new(invite))))
        }

        ServerOp::RevokeInvite(invite_code) => {
            let mut invite = get_invite(conn, server_id, &invite_code).await?;
            if invite.revoked_at.is_none() {
                let now = db::now();
                queries::invites::revoke(&mut *conn, &invite_code, now).await?;
                invite.revoked_at = Some(now);
            }
            Ok(Outcome::unchanged(ServerOutput::Invite(Box::new(invite))))
        }

        ServerOp::CreateBan { target, creator } => {
            if target.covers(&creator) {
                return Err(ApiError::BadRequest(
                    "You can't ban yourself or your own host".into(),
                ));
            }
            if target.user_name.as_deref() == Some("") {
                return Err(bad_request("The user to ban needs a name"));
            }
            let ban =
                queries::bans::insert(&mut *conn, server_id, target, creator)
                    .await?;
            let removed = state
                .members
                .keys()
                .filter(|user| ban.target.covers(user))
                .cloned()
                .collect::<Vec<_>>();
            let mut outcome = Outcome::unchanged(ServerOutput::Ban(
                Box::new(ban),
                removed.clone(),
            ));
            for user_ref in removed {
                queries::memberships::delete_local(
                    &mut *conn,
                    server_id,
                    user_ref.clone(),
                )
                .await?;
                outcome.updates.push(membership_deleted(
                    host,
                    server_id,
                    user_ref.clone(),
                ));
                outcome.changes.push(Change::RemoveMember(user_ref));
            }
            Ok(outcome)
        }

        ServerOp::DeleteBan(target) => {
            queries::bans::delete(&mut *conn, server_id, &target).await?;
            Ok(Outcome::unchanged(ServerOutput::Done))
        }

        ServerOp::CreateThread {
            channel_id,
            new_thread,
            creator,
        } => {
            let sent = [&new_thread.starter_message, &new_thread.first_message];
            for message in sent.into_iter().flatten() {
                let owner = TextChannelOwner::Server(server_id);
                check_displayed(&mut *conn, owner, state, message).await?;
            }
            create_thread(
                ctx,
                server_id,
                conn,
                channel_id,
                *new_thread,
                creator,
            )
            .await
        }

        ServerOp::UpdateThread { thread_id, update } => {
            if update.title == Some(None)
                && queries::threads::get_access(&mut *conn, thread_id)
                    .await?
                    .is_post
            {
                return Err(ApiError::invalid_field(
                    "title",
                    "Posts need a title",
                ));
            }
            let thread = queries::threads::update(
                conn, host, server_id, thread_id, &update,
            )
            .await?;
            let archive = Change::ArchiveTextChannel(
                thread.text_channel_id,
                thread.is_archived(),
            );
            Ok(Outcome::new(
                ServerOutput::Thread(Box::new(thread.clone())),
                thread_upserted(thread),
            )
            .with_change(archive))
        }

        ServerOp::DeleteThread(thread_id) => {
            // A post's starter message goes with its thread
            let post =
                queries::threads::get_post_starter(&mut *conn, thread_id)
                    .await?;
            let (channel_id, text_channel_id) =
                queries::threads::delete(&mut *conn, server_id, thread_id)
                    .await?;
            let server_ref = ServerRef::new(host.clone(), server_id);
            let mut outcome = Outcome::new(
                ServerOutput::Done,
                Update {
                    client: ClientWsUpdate::ThreadDeleted {
                        server_ref: server_ref.clone(),
                        channel_id,
                        thread_id,
                        text_channel_id,
                    },
                    federation: FederationWsUpdate::ThreadDeleted {
                        server_ref,
                        channel_id,
                        thread_id,
                        text_channel_id,
                    },
                },
            )
            .with_change(Change::RemoveTextChannel(text_channel_id));
            if let Some((forum_text_channel_id, message_id)) = post {
                let now =
                    channel::next_time(&mut *conn, forum_text_channel_id, None)
                        .await?;
                let message = queries::messages::delete(
                    conn,
                    host,
                    forum_text_channel_id,
                    message_id,
                    now,
                )
                .await?;
                outcome.updates.push(message_upserted(
                    TextChannelOwner::Server(server_id),
                    message,
                ));
            }
            Ok(outcome)
        }
    }
}

/// Start a thread beneath a text channel or forum of the server. The
/// thread's text channel is new, so no channel actor orders its messages yet.
async fn create_thread(
    ctx: &ActorCtx,
    server_id: ServerId,
    conn: &mut PgConnection,
    channel_id: ServerChannelId,
    new_thread: NewServerThread,
    creator: UserRef,
) -> ApiResult<Outcome<ServerOutput>> {
    let host = ctx.config.public_host();
    let parent = queries::channels::get_by_id(&mut *conn, host, channel_id)
        .await
        .map_err(|error| match error {
            ApiError::NotFound => bad_request("Parent channel not found"),
            error => error,
        })?;
    if parent.server_id != server_id {
        return Err(bad_request("Parent channel not found"));
    }
    let parent_text_channel_id = match parent.content {
        ServerChannelContent::Text { text_channel_id } => text_channel_id,
        ServerChannelContent::Forum { text_channel_id } => {
            return create_post(
                ctx,
                server_id,
                conn,
                channel_id,
                text_channel_id,
                new_thread,
                creator,
            )
            .await;
        }
        ServerChannelContent::Category | ServerChannelContent::Document => {
            return Err(bad_request(
                "Threads can only start in text channels or forums",
            ));
        }
    };
    if new_thread.starter_message.is_some() {
        return Err(bad_request(
            "Only posts send their starter message with them",
        ));
    }
    let Some(starter_message_id) = new_thread.starter_message_id else {
        return Err(bad_request(
            "Threads in text channels start from a message",
        ));
    };
    if let Some(first_message) = &new_thread.first_message {
        check_sent_with_thread(first_message, &creator)?;
        // A retry gets the thread it already started
        if let Some((thread_id, message_id)) = queries::threads::find_retried(
            &mut *conn,
            channel_id,
            starter_message_id,
            first_message,
        )
        .await?
        {
            let thread =
                queries::threads::get_by_id(&mut *conn, host, thread_id)
                    .await?;
            let message =
                queries::messages::get_by_id(&mut *conn, host, message_id)
                    .await?;
            return Ok(Outcome::unchanged(ServerOutput::CreatedThread(
                Box::new(CreatedServerThread {
                    thread,
                    starter_message: None,
                    first_message: Some(message),
                }),
            )));
        }
    }
    queries::threads::check_starter(
        &mut *conn,
        parent_text_channel_id,
        starter_message_id,
    )
    .await?;
    let (thread_id, text_channel_id) = queries::threads::insert(
        &mut *conn,
        server_id,
        channel_id,
        &new_thread,
        &creator,
    )
    .await?;
    let first_message = match &new_thread.first_message {
        Some(new_message) => Some(
            insert_sent_with_thread(
                &mut *conn,
                host,
                text_channel_id,
                new_message,
                db::now(),
            )
            .await?,
        ),
        None => None,
    };
    let thread =
        queries::threads::get_by_id(&mut *conn, host, thread_id).await?;
    let mut updates = vec![thread_upserted(thread.clone())];
    updates.extend(first_message.clone().map(|message| {
        message_upserted(TextChannelOwner::Server(server_id), message)
    }));
    Ok(Outcome {
        output: ServerOutput::CreatedThread(Box::new(CreatedServerThread {
            thread,
            starter_message: None,
            first_message,
        })),
        updates,
        user_updates: Vec::new(),
        changes: vec![Change::AddTextChannel(text_channel_id)],
    })
}

fn bad_request(message: &str) -> ApiError {
    ApiError::BadRequest(message.into())
}

/// A message that a thread's creator sends along with it, which replies to
/// nothing.
fn check_sent_with_thread(
    message: &NewMessage,
    creator: &UserRef,
) -> ApiResult<()> {
    if message.author != *creator {
        return Err(bad_request(
            "Messages sent with a thread are from its creator",
        ));
    }
    if message.reply_to.is_some() {
        return Err(bad_request(
            "Messages sent with a thread have nothing to reply to",
        ));
    }
    Ok(())
}

/// Insert a message sent along with a thread, which a retry check found no
/// thread for.
async fn insert_sent_with_thread(
    conn: &mut PgConnection,
    host: &Host,
    text_channel_id: TextChannelId,
    new_message: &NewMessage,
    now: OffsetDateTime,
) -> ApiResult<Message> {
    queries::messages::insert(
        conn,
        host,
        MessageId::new(),
        text_channel_id,
        new_message,
        now,
    )
    .await
    .map_err(|error| match error {
        ApiError::DuplicateMessage(_) => ApiError::Conflict(
            "That idempotency key was used for another message".into(),
        ),
        error => error,
    })
}

/// Start a post in a forum: a thread with a title, and its starter message,
/// sent in the forum along with it. Channel actors don't send messages in
/// forums, so the starter's time is chosen here, as they choose theirs.
async fn create_post(
    ctx: &ActorCtx,
    server_id: ServerId,
    conn: &mut PgConnection,
    channel_id: ServerChannelId,
    forum_text_channel_id: TextChannelId,
    new_thread: NewServerThread,
    creator: UserRef,
) -> ApiResult<Outcome<ServerOutput>> {
    let host = ctx.config.public_host();
    let Some(starter) = &new_thread.starter_message else {
        return Err(bad_request("Posts start with a message"));
    };
    if new_thread.starter_message_id.is_some()
        || new_thread.first_message.is_some()
    {
        return Err(bad_request("Posts start with a new message only"));
    }
    if new_thread.title.is_none() {
        return Err(ApiError::invalid_field("title", "Posts need a title"));
    }
    check_sent_with_thread(starter, &creator)?;
    // A retry gets the post it already started
    if let Some((thread_id, message_id)) = queries::threads::find_retried_post(
        &mut *conn,
        forum_text_channel_id,
        starter,
    )
    .await?
    {
        let thread =
            queries::threads::get_by_id(&mut *conn, host, thread_id).await?;
        let message =
            queries::messages::get_by_id(&mut *conn, host, message_id).await?;
        return Ok(Outcome::unchanged(ServerOutput::CreatedThread(Box::new(
            CreatedServerThread {
                thread,
                starter_message: Some(message),
                first_message: None,
            },
        ))));
    }
    let now =
        channel::next_time(&mut *conn, forum_text_channel_id, None).await?;
    let starter_message = insert_sent_with_thread(
        &mut *conn,
        host,
        forum_text_channel_id,
        starter,
        now,
    )
    .await?;
    let new_thread = NewServerThread {
        starter_message_id: Some(starter_message.id),
        ..new_thread
    };
    let (thread_id, text_channel_id) = queries::threads::insert(
        &mut *conn,
        server_id,
        channel_id,
        &new_thread,
        &creator,
    )
    .await?;
    let thread =
        queries::threads::get_by_id(&mut *conn, host, thread_id).await?;
    // Starting the thread changed the starter's thread
    let starter_message =
        queries::messages::get_by_id(&mut *conn, host, starter_message.id)
            .await?;
    let owner = TextChannelOwner::Server(server_id);
    Ok(Outcome {
        output: ServerOutput::CreatedThread(Box::new(CreatedServerThread {
            thread: thread.clone(),
            starter_message: Some(starter_message.clone()),
            first_message: None,
        })),
        updates: vec![
            thread_upserted(thread),
            message_upserted(owner, starter_message),
        ],
        user_updates: Vec::new(),
        changes: vec![Change::AddTextChannel(text_channel_id)],
    })
}

/// Create the server along with its creator's admin membership, so that it is
/// never visible without an admin, and any default channels.
async fn create(
    ctx: &ActorCtx,
    server_id: ServerId,
    conn: &mut PgConnection,
    new_server: NewServer,
    creator: UserRef,
) -> ApiResult<Outcome<ServerOutput>> {
    // Refuses a user deleted while this request waited
    queries::users::get_by_ref(&mut *conn, creator.clone()).await?;
    let server = queries::servers::insert(
        &mut *conn,
        &ctx.config,
        server_id,
        &new_server,
    )
    .await?;
    queries::memberships::insert_local(
        &mut *conn,
        server_id,
        &creator,
        ServerRole::Admin,
    )
    .await?;
    let membership =
        get_full_membership(conn, &ctx.config, server_id, &creator).await?;
    // The creator hears about the server before their membership.
    let mut updates = vec![
        server_upserted(server.clone()),
        membership_upserted(membership),
    ];
    let mut changes = vec![Change::AddMember(creator, Role::Admin)];
    if new_server.default_channels {
        let new_channel = NewServerChannel {
            kind: ServerChannelKind::Text,
            title: "general".into(),
            description: None,
            metadata: None,
            parent_channel_id: None,
        };
        let channel = queries::channels::insert(
            conn,
            ctx.config.public_host(),
            server_id,
            &new_channel,
        )
        .await?;
        if let ServerChannelContent::Text { text_channel_id } = channel.content
        {
            changes.push(Change::AddTextChannel(text_channel_id));
        }
        updates.push(channel_upserted(channel));
    }
    Ok(Outcome {
        output: ServerOutput::Server(server),
        updates,
        user_updates: Vec::new(),
        changes,
    })
}

async fn get_invite(
    conn: &mut PgConnection,
    server_id: ServerId,
    invite_code: &str,
) -> ApiResult<ServerInvite> {
    queries::invites::get(&mut *conn, server_id, Some(invite_code), None)
        .await?
        .pop()
        .ok_or(ApiError::NotFound)
}

/// The invite that lets an account join a server, if any.
async fn find_invite(
    conn: &mut PgConnection,
    server_id: ServerId,
    code: Option<&str>,
    user_ref: &UserRef,
    account_created_at: OffsetDateTime,
) -> ApiResult<Option<ServerInvite>> {
    let invite =
        queries::invites::find_admitting(conn, server_id, code, user_ref)
            .await?;
    Ok(invite.filter(|invite| {
        queries::invites::is_for_account(invite, account_created_at)
    }))
}

fn new_server_invite(
    new_invite: NewServerInvite,
    creator: UserRef,
) -> ApiResult<ServerInvite> {
    let max_uses = match (&new_invite.user_ref, new_invite.max_uses) {
        (_, Some(0)) => {
            return Err(ApiError::BadRequest(
                "An invite needs at least one use".into(),
            ));
        }
        (Some(_), Some(2..)) => {
            return Err(ApiError::BadRequest(
                "An invite for one user can only be used once".into(),
            ));
        }
        (Some(_), _) => Some(1),
        (None, max_uses) => max_uses,
    };
    let now = db::now();
    let expires_at = match new_invite.expires_at {
        Some(expires_at) => expires_at
            .map(|expires_at| db::storable_expiry(expires_at.0))
            .transpose()?,
        None if max_uses == Some(1) => Some(now + SINGLE_USE_INVITE_LIFETIME),
        None => Some(now + MULTI_USE_INVITE_LIFETIME),
    };
    Ok(ServerInvite {
        code: rand::distr::Alphanumeric
            .sample_string(&mut rand::rng(), INVITE_CODE_LENGTH),
        user_ref: new_invite.user_ref,
        max_uses,
        creator,
        created_at: now,
        expires_at,
        revoked_at: None,
        uses: Vec::new(),
    })
}

/// The outcome of adding a member or changing their role.
async fn membership_outcome(
    ctx: &ActorCtx,
    conn: &mut PgConnection,
    server_id: ServerId,
    user_ref: &UserRef,
) -> ApiResult<Outcome<ServerOutput>> {
    let membership =
        get_full_membership(conn, &ctx.config, server_id, user_ref).await?;
    let change = Change::AddMember(user_ref.clone(), membership.role.into());
    Ok(Outcome::new(
        ServerOutput::Membership(Box::new(membership.clone())),
        membership_upserted(membership),
    )
    .with_change(change))
}

fn server_upserted(server: Server) -> Update {
    Update {
        client: ClientWsUpdate::ServerUpserted(server.clone()),
        federation: FederationWsUpdate::ServerUpserted(server),
    }
}

fn channel_upserted(channel: ServerChannel) -> Update {
    Update {
        client: ClientWsUpdate::ChannelUpserted(channel.clone()),
        federation: FederationWsUpdate::ChannelUpserted(channel),
    }
}

fn membership_upserted(membership: FullServerMembership) -> Update {
    Update {
        client: ClientWsUpdate::MembershipUpserted(membership.clone()),
        federation: FederationWsUpdate::MembershipUpserted(membership),
    }
}

fn membership_deleted(
    host: &Host,
    server_id: ServerId,
    user_ref: UserRef,
) -> Update {
    let server_ref = ServerRef::new(host.clone(), server_id);
    Update {
        client: ClientWsUpdate::MembershipDeleted {
            server_ref: server_ref.clone(),
            user_ref: user_ref.clone(),
        },
        federation: FederationWsUpdate::MembershipDeleted {
            server_ref,
            user_ref,
        },
    }
}
