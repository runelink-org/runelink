//! The DM channel actor: one DM channel and its memberships.

use runelink_types::{
    channel::TextChannelOwner,
    dm_channel::{
        DmChannel, DmChannelId, DmChannelRole, DmChannelUpdate,
        FullDmChannelMembership,
    },
    user::{User, UserRef},
    ws::{ClientWsUpdate, FederationWsUpdate},
};
use sqlx::{PgConnection, Postgres, Transaction};
use time::OffsetDateTime;

use super::{
    ActorCtx, Change, Outcome, OwnerActor, OwnerMailbox, OwnerSender,
    OwnerState, Role, Update, begin_checked,
};
use crate::{
    auth::{Authorization, Requirement},
    auth_service::NAME_REUSE_DELAY,
    error::{ApiError, ApiResult},
    queries,
};

#[derive(Debug)]
pub(super) enum DmChannelOp {
    /// Insert a DM channel that its remote members' home hosts already cached.
    Create {
        dm_channel: DmChannel,
        members: Vec<(UserRef, DmChannelRole)>,
        remote_users: Vec<User>,
    },
    Update(DmChannelUpdate),
    /// Add a member, or change a member's role, which only admins may do.
    UpsertMember {
        user_ref: UserRef,
        role: DmChannelRole,
        remote_user: Option<User>,
    },
    /// Remove a member. When the last admin leaves, the member who joined
    /// first becomes one, and when the last member leaves, the DM channel is
    /// deleted.
    DeleteMember(UserRef),
}

#[derive(Debug)]
pub(super) enum DmChannelOutput {
    DmChannel(DmChannel),
    Membership(Box<FullDmChannelMembership>),
    Done,
}

pub(super) struct DmChannelActor;

impl OwnerActor for DmChannelActor {
    type Id = DmChannelId;
    type Op = DmChannelOp;
    type Output = DmChannelOutput;

    fn owner(dm_channel_id: DmChannelId) -> TextChannelOwner {
        TextChannelOwner::DmChannel(dm_channel_id)
    }

    fn mailbox(mailbox: &OwnerMailbox) -> Option<OwnerSender<Self>> {
        match mailbox {
            OwnerMailbox::DmChannel(mailbox) => Some(mailbox.clone()),
            _ => None,
        }
    }

    fn creates(op: &DmChannelOp) -> bool {
        matches!(op, DmChannelOp::Create { .. })
    }

    async fn execute(
        ctx: &ActorCtx,
        dm_channel_id: DmChannelId,
        state: &OwnerState,
        mut op: DmChannelOp,
        mut auth: Authorization,
    ) -> ApiResult<(Transaction<'static, Postgres>, Outcome<DmChannelOutput>)>
    {
        let owner = TextChannelOwner::DmChannel(dm_channel_id);
        if let DmChannelOp::UpsertMember {
            user_ref,
            role,
            remote_user,
        } = &mut op
        {
            match state.members.get(user_ref) {
                // Another request added them while this one had their home
                // host cache the membership. Adding them again announces
                // their membership as it is, which replaces what was cached.
                Some(current) if remote_user.is_some() => {
                    *role = (*current).into();
                }
                Some(current) if *current != Role::from(*role) => {
                    auth = auth.and(Requirement::DmChannelAdmin(
                        ctx.config.local_ref(dm_channel_id),
                    ));
                }
                _ => {}
            }
        }
        let mut tx = begin_checked(ctx, owner, state, &auth).await?;
        if let DmChannelOp::UpsertMember {
            user_ref,
            role,
            remote_user,
        } = &op
        {
            check_upsert(ctx, state, user_ref, *role, remote_user.is_some())?;
        }
        let outcome = apply(ctx, dm_channel_id, state, &mut tx, op).await?;
        Ok((tx, outcome))
    }
}

/// Rules on adding members and changing roles that depend on the current
/// members.
fn check_upsert(
    ctx: &ActorCtx,
    state: &OwnerState,
    user_ref: &UserRef,
    role: DmChannelRole,
    prepared: bool,
) -> ApiResult<()> {
    match state.members.get(user_ref) {
        // The remote user's home host was not asked to cache the membership,
        // since it was a member when this request started.
        None if !prepared
            && ctx.config.locality(&user_ref.host).is_remote() =>
        {
            Err(ApiError::Conflict(format!(
                "{user_ref} is no longer a member of the group DM channel"
            )))
        }
        None if state.members.len() >= ctx.config.max_group_dm_members => {
            Err(ApiError::BadRequest(format!(
                "Group DM channels on this host have at most {} members",
                ctx.config.max_group_dm_members
            )))
        }
        Some(Role::Admin)
            if role == DmChannelRole::Member && admin_count(state) == 1 =>
        {
            Err(ApiError::BadRequest(
                "A group DM channel's only admin cannot be demoted".into(),
            ))
        }
        _ => Ok(()),
    }
}

fn admin_count(state: &OwnerState) -> usize {
    state
        .members
        .values()
        .filter(|role| **role == Role::Admin)
        .count()
}

async fn apply(
    ctx: &ActorCtx,
    dm_channel_id: DmChannelId,
    state: &OwnerState,
    conn: &mut PgConnection,
    op: DmChannelOp,
) -> ApiResult<Outcome<DmChannelOutput>> {
    let host = ctx.config.public_host();
    match op {
        DmChannelOp::Create {
            dm_channel,
            members,
            remote_users,
        } => {
            // In a stable order, so that concurrent creations lock users in
            // the same order.
            let mut remote_users = remote_users;
            remote_users.sort_by(|a, b| {
                (a.host.as_str(), &a.name).cmp(&(b.host.as_str(), &b.name))
            });
            for remote_user in &remote_users {
                queries::users::upsert_remote(
                    &mut *conn,
                    remote_user,
                    NAME_REUSE_DELAY,
                )
                .await?;
            }
            queries::dm_channels::insert(conn, &dm_channel).await?;
            let mut changes =
                vec![Change::AddTextChannel(dm_channel.text_channel_id)];
            for (user_ref, role) in members {
                // Refuses home users deleted while this request waited.
                queries::dm_channels::upsert_member(
                    &mut *conn,
                    dm_channel_id,
                    &user_ref,
                    role,
                    dm_channel.created_at,
                )
                .await?;
                changes.push(Change::AddMember(user_ref, role.into()));
            }
            Ok(Outcome {
                output: DmChannelOutput::DmChannel(dm_channel.clone()),
                updates: vec![dm_channel_upserted(dm_channel)],
                user_updates: Vec::new(),
                changes,
            })
        }

        DmChannelOp::Update(update) => {
            let dm_channel = queries::dm_channels::update(
                conn,
                host,
                dm_channel_id,
                &update,
            )
            .await?;
            Ok(Outcome::new(
                DmChannelOutput::DmChannel(dm_channel.clone()),
                dm_channel_upserted(dm_channel),
            ))
        }

        DmChannelOp::UpsertMember {
            user_ref,
            role,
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
            let joined = !state.members.contains_key(&user_ref);
            let membership =
                upsert_member(ctx, conn, dm_channel_id, &user_ref, role)
                    .await?;
            let outcome = Outcome::new(
                DmChannelOutput::Membership(Box::new(membership.clone())),
                membership_upserted(membership),
            )
            .with_change(Change::AddMember(user_ref.clone(), role.into()));
            if !joined {
                return Ok(outcome);
            }
            outcome
                .with_seeded_read_positions(
                    ctx,
                    conn,
                    TextChannelOwner::DmChannel(dm_channel_id),
                    user_ref,
                )
                .await
        }

        DmChannelOp::DeleteMember(user_ref) => {
            queries::dm_channels::delete_member(
                &mut *conn,
                dm_channel_id,
                &user_ref,
            )
            .await?;
            let dm_channel_ref = ctx.config.local_ref(dm_channel_id);
            // They were the last member.
            if state.members.len() == 1 {
                queries::dm_channels::delete(&mut *conn, dm_channel_id).await?;
                return Ok(Outcome::new(
                    DmChannelOutput::Done,
                    Update {
                        client: ClientWsUpdate::DmChannelDeleted {
                            dm_channel_ref: dm_channel_ref.clone(),
                        },
                        federation: FederationWsUpdate::DmChannelDeleted {
                            dm_channel_ref,
                        },
                    },
                )
                .with_change(Change::Delete));
            }
            let mut outcome = Outcome::new(
                DmChannelOutput::Done,
                Update {
                    client: ClientWsUpdate::DmMembershipDeleted {
                        dm_channel_ref: dm_channel_ref.clone(),
                        user_ref: user_ref.clone(),
                    },
                    federation: FederationWsUpdate::DmMembershipDeleted {
                        dm_channel_ref,
                        user_ref: user_ref.clone(),
                    },
                },
            )
            .with_change(Change::RemoveMember(user_ref.clone()));
            let last_admin = state.members.get(&user_ref) == Some(&Role::Admin)
                && admin_count(state) == 1;
            if last_admin
                && let Some(promoted) =
                    queries::dm_channels::get_longest_standing_member(
                        &mut *conn,
                        dm_channel_id,
                    )
                    .await?
            {
                let membership = upsert_member(
                    ctx,
                    conn,
                    dm_channel_id,
                    &promoted,
                    DmChannelRole::Admin,
                )
                .await?;
                outcome.updates.push(membership_upserted(membership));
                outcome
                    .changes
                    .push(Change::AddMember(promoted, Role::Admin));
            }
            Ok(outcome)
        }
    }
}

async fn upsert_member(
    ctx: &ActorCtx,
    conn: &mut PgConnection,
    dm_channel_id: DmChannelId,
    user_ref: &UserRef,
    role: DmChannelRole,
) -> ApiResult<FullDmChannelMembership> {
    queries::dm_channels::upsert_member(
        &mut *conn,
        dm_channel_id,
        user_ref,
        role,
        OffsetDateTime::now_utc(),
    )
    .await?;
    let member =
        queries::dm_channels::get_member(&mut *conn, dm_channel_id, user_ref)
            .await?;
    let dm_channel = queries::dm_channels::get_by_id(
        &mut *conn,
        ctx.config.public_host(),
        dm_channel_id,
    )
    .await?;
    Ok(FullDmChannelMembership {
        dm_channel,
        user: member.user,
        role: member.role,
        joined_at: member.joined_at,
        updated_at: member.updated_at,
        synced_at: None,
    })
}

fn dm_channel_upserted(dm_channel: DmChannel) -> Update {
    Update {
        client: ClientWsUpdate::DmChannelUpserted(dm_channel.clone()),
        federation: FederationWsUpdate::DmChannelUpserted(dm_channel),
    }
}

fn membership_upserted(membership: FullDmChannelMembership) -> Update {
    Update {
        client: ClientWsUpdate::DmMembershipUpserted(membership.clone()),
        federation: FederationWsUpdate::DmMembershipUpserted(membership),
    }
}
