//! The server actor: the server itself, its channel tree, and its memberships.

use runelink_types::{
    channel::{
        NewServerChannel, ServerChannel, ServerChannelContent, ServerChannelId,
        ServerChannelKind, ServerChannelMove, ServerChannelUpdate,
        TextChannelOwner,
    },
    server::{
        FullServerMembership, NewServer, NewServerMembership, Server, ServerId,
        ServerRef, ServerRole, ServerUpdate,
    },
    user::{User, UserRef},
    ws::{ClientWsUpdate, FederationWsUpdate},
};
use sqlx::{PgConnection, Postgres, Transaction};

use super::{
    ActorCtx, Change, Outcome, OwnerActor, OwnerMailbox, OwnerSender,
    OwnerState, Role, Update, begin_checked,
};
use crate::{
    auth::Authorization,
    auth_service::NAME_REUSE_DELAY,
    channel_tree,
    error::{ApiError, ApiResult},
    queries,
};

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
    MoveChannel {
        channel_id: ServerChannelId,
        channel_move: ServerChannelMove,
    },
    DeleteChannel(ServerChannelId),
    UpsertMembership {
        new_membership: NewServerMembership,
        remote_user: Option<User>,
    },
    DeleteMembership(UserRef),
}

#[derive(Debug)]
pub(super) enum ServerOutput {
    Server(Server),
    Channel(ServerChannel),
    Channels(Vec<ServerChannel>),
    Membership(Box<FullServerMembership>),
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
            if let ServerChannelContent::Text { text_channel_id } =
                channel.content
            {
                outcome = outcome
                    .with_change(Change::AddTextChannel(text_channel_id));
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

        ServerOp::MoveChannel {
            channel_id,
            channel_move,
        } => {
            let channels =
                queries::channels::list(&mut *conn, host, Some(server_id))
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
            outcome
                .changes
                .extend(text_channel_id.map(Change::RemoveTextChannel));
            Ok(outcome)
        }

        ServerOp::UpsertMembership {
            new_membership,
            remote_user,
        } => {
            if let Some(remote_user) = &remote_user {
                queries::users::upsert_remote(
                    &mut *conn,
                    remote_user,
                    NAME_REUSE_DELAY,
                )
                .await?;
            }
            let user_ref = new_membership.user_ref.clone();
            let joined = !state.members.contains_key(&user_ref);
            let membership =
                upsert_membership(ctx, conn, &new_membership).await?;
            let change = Change::AddMember(
                membership.user.as_ref(),
                membership.role.into(),
            );
            let outcome = Outcome::new(
                ServerOutput::Membership(Box::new(membership.clone())),
                membership_upserted(membership),
            )
            .with_change(change);
            if !joined {
                return Ok(outcome);
            }
            outcome
                .with_seeded_read_positions(
                    ctx,
                    conn,
                    TextChannelOwner::Server(server_id),
                    user_ref,
                )
                .await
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
                Update {
                    client: ClientWsUpdate::MembershipDeleted {
                        server_ref: ServerRef::new(host.clone(), server_id),
                        user_ref: user_ref.clone(),
                    },
                    federation: FederationWsUpdate::MembershipDeleted {
                        server_ref: ServerRef::new(host.clone(), server_id),
                        user_ref: user_ref.clone(),
                    },
                },
            )
            .with_change(Change::RemoveMember(user_ref)))
        }
    }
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
    if ctx.config.locality(&creator.host).is_local() {
        // Never recreate a home user deleted while this request waited
        queries::users::get_by_ref(&mut *conn, creator.clone()).await?;
    } else {
        // Creates the record for federated users from other hosts
        queries::users::ensure_exists(
            &mut *conn,
            creator.clone(),
            NAME_REUSE_DELAY,
        )
        .await?;
    }
    let server = queries::servers::insert(
        &mut *conn,
        &ctx.config,
        server_id,
        &new_server,
    )
    .await?;
    let new_membership = NewServerMembership {
        user_ref: creator,
        server_ref: server.to_ref(),
        role: ServerRole::Admin,
    };
    let membership = upsert_membership(ctx, conn, &new_membership).await?;
    // The creator hears about the server before their membership.
    let mut updates = vec![
        server_upserted(server.clone()),
        membership_upserted(membership),
    ];
    let mut changes =
        vec![Change::AddMember(new_membership.user_ref, Role::Admin)];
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

async fn upsert_membership(
    ctx: &ActorCtx,
    conn: &mut PgConnection,
    new_membership: &NewServerMembership,
) -> ApiResult<FullServerMembership> {
    let member =
        queries::memberships::upsert_local(conn, new_membership).await?;
    let membership = queries::memberships::get_local_by_user_and_server(
        &mut *conn,
        &ctx.config,
        new_membership.server_ref.id,
        new_membership.user_ref.clone(),
    )
    .await?;
    Ok(FullServerMembership {
        server: membership.server,
        user: member.user,
        role: membership.role,
        joined_at: membership.joined_at,
        updated_at: membership.updated_at,
        synced_at: membership.synced_at,
    })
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
