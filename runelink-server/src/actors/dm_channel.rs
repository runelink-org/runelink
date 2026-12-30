//! The DM channel actor: one DM channel and its memberships.

use runelink_types::{
    channel::TextChannelOwner,
    dm_channel::{
        DmChannel, DmChannelId, DmChannelMembershipUpdate, DmChannelRef,
        DmChannelRole, DmChannelUpdate, FullDmChannelMembership,
    },
    profile::{FullProfile, ProfileId, ProfileUpdate},
    user::{User, UserRef},
    ws::{ClientWsUpdate, FederationWsUpdate},
};
use sqlx::{PgConnection, Postgres, Transaction};
use time::OffsetDateTime;

use super::{
    ActorCtx, Change, Outcome, OwnerActor, OwnerMailbox, OwnerSender,
    OwnerState, Role, Update, begin_checked, profile_upserted,
};
use crate::{
    auth::Authorization,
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
    /// Add a member. The home host of a remote user already cached their
    /// membership.
    CreateMember {
        user_ref: UserRef,
        role: DmChannelRole,
        remote_user: Option<User>,
    },
    /// Tell the home host of a user who couldn't be added whether they are a
    /// member, as it may have cached the membership they would have had.
    SettleMember(UserRef),
    UpdateMember {
        user_ref: UserRef,
        update: DmChannelMembershipUpdate,
    },
    /// Change a message profile.
    UpdateProfile {
        profile_id: ProfileId,
        update: ProfileUpdate,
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
    Profile(FullProfile),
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
        op: DmChannelOp,
        auth: Authorization,
    ) -> ApiResult<(Transaction<'static, Postgres>, Outcome<DmChannelOutput>)>
    {
        let owner = TextChannelOwner::DmChannel(dm_channel_id);
        let mut tx = begin_checked(ctx, owner, state, &auth).await?;
        let outcome = apply(ctx, dm_channel_id, state, &mut tx, op).await?;
        Ok((tx, outcome))
    }
}

fn is_only_admin(state: &OwnerState, user_ref: &UserRef) -> bool {
    let admins = state.members.values().filter(|role| **role == Role::Admin);
    state.members.get(user_ref) == Some(&Role::Admin) && admins.count() == 1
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
                queries::users::upsert_remote(&mut *conn, remote_user).await?;
            }
            queries::dm_channels::insert(conn, &dm_channel).await?;
            let mut changes =
                vec![Change::AddTextChannel(dm_channel.text_channel_id)];
            for (user_ref, role) in members {
                // Refuses home users deleted while this request waited.
                queries::dm_channels::insert_member(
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

        DmChannelOp::CreateMember {
            user_ref,
            role,
            remote_user,
        } => {
            if state.members.contains_key(&user_ref) {
                return Err(ApiError::Conflict(format!(
                    "{user_ref} is already a member of the group DM channel"
                )));
            }
            if state.members.len() >= ctx.config.max_group_dm_members {
                return Err(ApiError::BadRequest(format!(
                    "Group DM channels on this host have at most {} members",
                    ctx.config.max_group_dm_members
                )));
            }
            if let Some(remote_user) = &remote_user {
                queries::users::upsert_remote(&mut *conn, remote_user).await?;
            }
            queries::dm_channels::insert_member(
                &mut *conn,
                dm_channel_id,
                &user_ref,
                role,
                OffsetDateTime::now_utc(),
            )
            .await?;
            membership_outcome(ctx, conn, dm_channel_id, &user_ref)
                .await?
                .with_seeded_read_positions(
                    ctx,
                    conn,
                    TextChannelOwner::DmChannel(dm_channel_id),
                    user_ref,
                )
                .await
        }

        DmChannelOp::SettleMember(user_ref) => {
            let update = if let Some(role) = state.members.get(&user_ref) {
                // Saving their role again bumps `updated_at`, so that this
                // replaces what was cached.
                queries::dm_channels::update_member(
                    &mut *conn,
                    dm_channel_id,
                    &user_ref,
                    (*role).into(),
                )
                .await?;
                membership_upserted(
                    get_membership(ctx, conn, dm_channel_id, &user_ref).await?,
                )
            } else {
                membership_deleted(
                    ctx.config.local_ref(dm_channel_id),
                    user_ref.clone(),
                )
            };
            Ok(Outcome::unchanged(DmChannelOutput::Done)
                .with_user_update(user_ref, update))
        }

        DmChannelOp::UpdateMember { user_ref, update } => {
            if update.role == DmChannelRole::Member
                && is_only_admin(state, &user_ref)
            {
                return Err(ApiError::BadRequest(
                    "A group DM channel's only admin cannot be demoted".into(),
                ));
            }
            queries::dm_channels::update_member(
                &mut *conn,
                dm_channel_id,
                &user_ref,
                update.role,
            )
            .await?;
            membership_outcome(ctx, conn, dm_channel_id, &user_ref).await
        }

        DmChannelOp::UpdateProfile { profile_id, update } => {
            let owner = TextChannelOwner::DmChannel(dm_channel_id);
            let profile =
                queries::profiles::update(conn, profile_id, &update).await?;
            Ok(Outcome::new(
                DmChannelOutput::Profile(profile.clone()),
                profile_upserted(host, owner, profile.profile),
            ))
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
                membership_deleted(dm_channel_ref, user_ref.clone()),
            )
            .with_change(Change::RemoveMember(user_ref.clone()));
            if is_only_admin(state, &user_ref)
                && let Some(promoted) =
                    queries::dm_channels::get_longest_standing_member(
                        &mut *conn,
                        dm_channel_id,
                    )
                    .await?
            {
                queries::dm_channels::update_member(
                    &mut *conn,
                    dm_channel_id,
                    &promoted,
                    DmChannelRole::Admin,
                )
                .await?;
                let membership =
                    get_membership(ctx, conn, dm_channel_id, &promoted).await?;
                outcome.updates.push(membership_upserted(membership));
                outcome
                    .changes
                    .push(Change::AddMember(promoted, Role::Admin));
            }
            Ok(outcome)
        }
    }
}

/// The outcome of adding a member or changing their role.
async fn membership_outcome(
    ctx: &ActorCtx,
    conn: &mut PgConnection,
    dm_channel_id: DmChannelId,
    user_ref: &UserRef,
) -> ApiResult<Outcome<DmChannelOutput>> {
    let membership = get_membership(ctx, conn, dm_channel_id, user_ref).await?;
    let change = Change::AddMember(user_ref.clone(), membership.role.into());
    Ok(Outcome::new(
        DmChannelOutput::Membership(Box::new(membership.clone())),
        membership_upserted(membership),
    )
    .with_change(change))
}

async fn get_membership(
    ctx: &ActorCtx,
    conn: &mut PgConnection,
    dm_channel_id: DmChannelId,
    user_ref: &UserRef,
) -> ApiResult<FullDmChannelMembership> {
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

fn membership_deleted(
    dm_channel_ref: DmChannelRef,
    user_ref: UserRef,
) -> Update {
    Update {
        client: ClientWsUpdate::DmMembershipDeleted {
            dm_channel_ref: dm_channel_ref.clone(),
            user_ref: user_ref.clone(),
        },
        federation: FederationWsUpdate::DmMembershipDeleted {
            dm_channel_ref,
            user_ref,
        },
    }
}
