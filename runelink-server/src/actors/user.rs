//! The user actor: changes to one user's record. It stops once it has had
//! nothing to do for a while.
//!
//! A user actor may wait on owner actors, to remove the user's memberships
//! before the user, but owner actors never wait on user actors.

use std::{collections::BTreeSet, time::Duration};

use runelink_types::{
    channel::TextChannelOwner,
    host::Host,
    server::{Server, ServerId, ServerMove, ServerRef},
    user::{NewUser, User, UserAccount, UserProfile, UserRef, UserUpdate},
    ws::{ClientWsUpdate, FederationWsUpdate},
};
use tokio::sync::mpsc;

use super::{Actors, Envelope, MAILBOX_CAPACITY, UserMailbox};
use crate::{
    auth::{Authorization, Facts, Role},
    config::HostConfig,
    db::DbPool,
    error::{ApiError, ApiResult},
    queries,
};

/// How long a user actor waits for another operation before stopping.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// Attempts at removing a home user's memberships before giving up, in case
/// new ones keep appearing meanwhile.
const DELETE_ATTEMPTS: usize = 3;

/// How a new home user can log in.
#[derive(Debug)]
pub enum FirstLogin {
    Password {
        hash: String,
    },
    /// Another user of this host can log in as the new one.
    Manager {
        name: String,
    },
}

#[derive(Debug)]
pub(super) enum UserOp {
    /// Create a home user, who can't log in without a first login.
    Create {
        new_user: NewUser,
        first_login: Option<FirstLogin>,
    },
    /// Change a home user, telling every host that knows them.
    UpdateHome(UserUpdate),
    /// Store a remote user as their home host changed them.
    UpsertRemote(User),
    /// Move a server among those a home user is in, telling their clients.
    MoveServer {
        server_ref: ServerRef,
        server_move: ServerMove,
    },
    /// Delete a home user, telling every host that knows them.
    DeleteHome,
    /// Delete the record of a remote user's account, unless another one has the
    /// name now.
    DeleteRemote(UserAccount),
}

#[derive(Debug)]
pub(super) enum UserOutput {
    User(User),
    ServerOrder(Vec<ServerRef>),
    Profile(UserProfile),
    Done,
}

pub(super) fn spawn(actors: Actors, user_ref: UserRef) -> UserMailbox {
    let (mailbox, mut inbox) =
        mpsc::channel::<Envelope<UserOp, UserOutput>>(MAILBOX_CAPACITY);
    tokio::spawn(async move {
        loop {
            match tokio::time::timeout(IDLE_TIMEOUT, inbox.recv()).await {
                Ok(Some(Envelope { op, auth, reply })) => {
                    let mut facts = UserFacts {
                        db_pool: &actors.ctx.db_pool,
                    };
                    let result = match auth
                        .check(&actors.ctx.config, &mut facts)
                        .await
                    {
                        Ok(()) => execute(&actors, &user_ref, op).await,
                        Err(error) => Err(error),
                    };
                    let _ = reply.send(result);
                }
                Ok(None) => return,
                // Callers take a mailbox only while holding the registry and
                // drop it once their operation is queued, so while the
                // registry is held, the registry's own copy being the only one
                // means nobody is about to queue anything.
                Err(_) => {
                    let mut registry = actors.registry.lock().await;
                    if inbox.is_empty()
                        && registry
                            .users
                            .get(&user_ref)
                            .is_some_and(|mailbox| mailbox.strong_count() == 1)
                    {
                        registry.users.remove(&user_ref);
                        return;
                    }
                }
            }
        }
    });
    mailbox
}

/// User actors know no server's or DM channel's members, so requirements on
/// them stay at the edge and fail here.
struct UserFacts<'a> {
    db_pool: &'a DbPool,
}

impl Facts for UserFacts<'_> {
    async fn user(&mut self, user_ref: &UserRef) -> ApiResult<Option<User>> {
        queries::users::find_by_ref(self.db_pool, user_ref.clone()).await
    }

    async fn role(
        &mut self,
        _host: &Host,
        _owner: TextChannelOwner,
        _user_ref: &UserRef,
    ) -> ApiResult<Option<Role>> {
        Ok(None)
    }

    async fn server(
        &mut self,
        _config: &HostConfig,
        _server_id: ServerId,
    ) -> ApiResult<Server> {
        Err(ApiError::NotFound)
    }
}

async fn execute(
    actors: &Actors,
    user_ref: &UserRef,
    op: UserOp,
) -> ApiResult<UserOutput> {
    let ctx = &actors.ctx;
    match op {
        UserOp::Create {
            new_user,
            first_login,
        } => {
            let mut tx = ctx.db_pool.begin().await?;
            let user = queries::users::insert(&mut tx, &new_user)
                .await
                .map_err(|error| match error {
                    ApiError::UniqueViolation => {
                        ApiError::Conflict("The name is already taken".into())
                    }
                    error => error,
                })?;
            let user_ref = user.as_ref();
            match first_login {
                Some(FirstLogin::Password { hash }) => {
                    queries::logins::insert_password(
                        &mut *tx, &user_ref, &hash,
                    )
                    .await?;
                }
                Some(FirstLogin::Manager { name }) => {
                    queries::logins::insert_manager(&mut *tx, &user_ref, &name)
                        .await?;
                }
                None => {}
            }
            tx.commit().await?;
            let _ = ctx
                .client_ws_manager
                .broadcast_update(ClientWsUpdate::UserUpserted(user.clone()))
                .await;
            Ok(UserOutput::User(user))
        }

        UserOp::UpdateHome(update) => {
            // The hosts they are in may not be connected, and those that only
            // have their messages are told if they are.
            let mut hosts = queries::memberships::get_remote_hosts_for_user(
                &*ctx.db_pool,
                user_ref,
            )
            .await?
            .into_iter()
            .collect::<BTreeSet<_>>();
            let profile =
                queries::users::update(&ctx.db_pool, user_ref, update).await?;
            // Without the bio, which is asked for where it is shown. The newer
            // `updated_at` tells those showing it that it may have changed.
            let user = &profile.user;
            let _ = ctx
                .client_ws_manager
                .broadcast_update(ClientWsUpdate::UserUpserted(user.clone()))
                .await;
            hosts.extend(ctx.federation_ws_manager.connected_hosts().await);
            ctx.federation_ws_manager
                .send_update_to_hosts(
                    &hosts,
                    FederationWsUpdate::RemoteUserUpserted(user.clone()),
                )
                .await;
            Ok(UserOutput::Profile(profile))
        }

        UserOp::UpsertRemote(user) => {
            // Stored even for a user unknown here, so that a join in flight
            // with an older copy doesn't bring it back.
            let mut tx = ctx.db_pool.begin().await?;
            let stored = queries::users::upsert_remote(&mut tx, &user).await?;
            tx.commit().await?;
            if let Some(user) = stored {
                let _ = ctx
                    .client_ws_manager
                    .broadcast_update(ClientWsUpdate::UserUpserted(user))
                    .await;
            }
            Ok(UserOutput::Done)
        }

        UserOp::MoveServer {
            server_ref,
            server_move,
        } => {
            let mut server_refs: Vec<_> = queries::memberships::get_by_user(
                &ctx.db_pool,
                &ctx.config,
                user_ref.clone(),
            )
            .await?
            .into_iter()
            .map(|membership| membership.server.to_ref())
            .collect();
            let from = server_refs
                .iter()
                .position(|other| *other == server_ref)
                .ok_or(ApiError::NotFound)?;
            server_refs.remove(from);
            let to = (server_move.index as usize).min(server_refs.len());
            server_refs.insert(to, server_ref);
            queries::memberships::update_positions(
                &*ctx.db_pool,
                user_ref,
                &server_refs,
            )
            .await?;
            let _ = ctx
                .client_ws_manager
                .send_update_to_users(
                    [user_ref],
                    ClientWsUpdate::ServersMoved {
                        server_refs: server_refs.clone(),
                    },
                )
                .await;
            Ok(UserOutput::ServerOrder(server_refs))
        }

        UserOp::DeleteHome => {
            let account =
                queries::users::get_by_ref(&*ctx.db_pool, user_ref.clone())
                    .await?
                    .into();
            delete(actors, &account).await?;
            ctx.client_ws_manager.deauthenticate_user(user_ref).await;
            let _ = ctx
                .client_ws_manager
                .broadcast_update(ClientWsUpdate::UserDeleted {
                    user_ref: user_ref.clone(),
                })
                .await;
            // Every connected peer, not only the hosts of the servers they are
            // known to belong to, which misses a join still in flight.
            let _ = ctx
                .federation_ws_manager
                .broadcast_update(FederationWsUpdate::RemoteUserDeleted(
                    account,
                ))
                .await;
            Ok(UserOutput::Done)
        }

        UserOp::DeleteRemote(account) => {
            // Recorded first, even for a user unknown here, so that joins in
            // flight are refused rather than keep the deletion retrying.
            queries::users::mark_deleted(&ctx.db_pool, &account).await?;
            let stored =
                queries::users::find_by_ref(&*ctx.db_pool, user_ref.clone())
                    .await?;
            match stored {
                Some(stored) if stored.created_at != account.created_at => {
                    return Ok(UserOutput::Done);
                }
                Some(_) => delete(actors, &account).await?,
                None => {}
            }
            let _ = ctx
                .client_ws_manager
                .broadcast_update(ClientWsUpdate::UserDeleted {
                    user_ref: user_ref.clone(),
                })
                .await;
            Ok(UserOutput::Done)
        }
    }
}

/// Remove the user's memberships through their servers' and DM channels'
/// actors, then the user. The database refuses to delete a user who still has
/// memberships, so one added meanwhile is removed on the next attempt rather
/// than bypassing its owner's actor. One-to-one DM channels keep their other
/// member.
async fn delete(actors: &Actors, account: &UserAccount) -> ApiResult<()> {
    let user_ref = &account.user_ref;
    let ctx = &actors.ctx;
    for _ in 0..DELETE_ATTEMPTS {
        // The database refuses this too, but only after the memberships are
        // gone.
        let linked =
            queries::logins::get_users_by_manager(&ctx.db_pool, user_ref)
                .await?;
        if !linked.is_empty() {
            let names: Vec<_> =
                linked.iter().map(|user| user.name.as_str()).collect();
            return Err(ApiError::Conflict(format!(
                "The user has linked accounts, which must be deleted first: {}",
                names.join(", ")
            )));
        }
        let server_ids = queries::memberships::get_local_server_ids_for_user(
            &*ctx.db_pool,
            user_ref,
        )
        .await?;
        for server_id in server_ids {
            match actors
                .delete_membership(
                    server_id,
                    user_ref.clone(),
                    Authorization::host(),
                )
                .await
            {
                // Left or deleted meanwhile
                Ok(()) | Err(ApiError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        let dm_channel_ids = queries::dm_channels::get_local_ids_for_user(
            &*ctx.db_pool,
            user_ref,
        )
        .await?;
        for dm_channel_id in dm_channel_ids {
            match actors
                .delete_dm_membership(
                    dm_channel_id,
                    user_ref.clone(),
                    Authorization::host(),
                )
                .await
            {
                Ok(()) | Err(ApiError::NotFound) => {}
                Err(error) => return Err(error),
            }
        }
        match queries::users::delete(&ctx.db_pool, account).await {
            Err(ApiError::ForeignKeyViolation) => continue,
            result => return result,
        }
    }
    Err(ApiError::Conflict(
        "The user keeps joining servers or DM channels; try again later".into(),
    ))
}
