use log::debug;
use runelink_types::{
    channel::{TextChannelOwner, TextChannelOwnerRef},
    dm_channel::{
        DmChannelRef, FullDmChannelMembership, NewDmChannelMembership,
    },
    host::Host,
    presence::OwnedChannelTyping,
    reaction::OwnedReactionsUpdate,
    read_position::ReadPosition,
    server::{FullServerMembership, ServerRef},
    user::UserRef,
    ws::{
        ClientWsUpdate, FederationWsConnectionState, FederationWsReply,
        FederationWsRequest, FederationWsUpdate,
    },
};

use super::shared::authorize_federation;
use crate::{
    auth::{Authorization, Requirement},
    db,
    error::{ApiError, ApiResult},
    ids::ConnId,
    ops, presence, queries,
    state::AppState,
};

/// Check read positions that a peer gives. Only the positions' times are
/// read, not their marks'.
fn check_position_times(read_positions: &[ReadPosition]) -> ApiResult<()> {
    let mut messages = read_positions
        .iter()
        .filter_map(|position| position.message);
    if messages.all(|message| db::is_storable(message.created_at)) {
        return Ok(());
    }
    Err(ApiError::BadRequest(
        "Read position times must be to the microsecond, within years 0 to \
        9999 in UTC"
            .into(),
    ))
}

/// Fanout a remote server update to the server's cached local members (best
/// effort). Updates for servers that are not cached are dropped.
async fn fanout_remote_server_update(
    state: &AppState,
    server_ref: &ServerRef,
    client_update: ClientWsUpdate,
) -> ApiResult<()> {
    let Some(local_users) = queries::memberships::get_remote_server_members(
        &state.db_pool,
        server_ref,
    )
    .await?
    else {
        return Ok(());
    };
    let _ = state
        .client_ws_manager
        .send_update_to_users(local_users, client_update)
        .await;
    Ok(())
}

/// Fanout a remote DM channel update to its local members whose memberships are
/// announced (best effort).
async fn fanout_remote_dm_channel_update(
    state: &AppState,
    dm_channel_ref: &DmChannelRef,
    client_update: ClientWsUpdate,
) -> ApiResult<()> {
    let local_users = queries::dm_channels::get_remote_members(
        &state.db_pool,
        dm_channel_ref,
    )
    .await?;
    let _ = state
        .client_ws_manager
        .send_update_to_users(local_users, client_update)
        .await;
    Ok(())
}

/// Handle a federation websocket update from `sender`, which must own what
/// the update is about.
pub(super) async fn handle_federation_update(
    state: &AppState,
    sender: &Host,
    update: FederationWsUpdate,
) -> ApiResult<()> {
    debug!("WS federation: update from {sender}: {update:#?}");
    if state.config.locality(sender).is_local() {
        return Err(ApiError::AuthError(
            "Federation updates cannot come from the local host".into(),
        ));
    }
    if let Some(owner) = update.owner()
        && owner != sender
    {
        return Err(ApiError::AuthError(format!(
            "{sender} cannot send updates about resources on {owner}"
        )));
    }
    // A peer that didn't hear of a deletion may still have the memberships of
    // an earlier account with a local user's name, which aren't theirs.
    if let FederationWsUpdate::MembershipUpserted(FullServerMembership {
        user,
        ..
    })
    | FederationWsUpdate::DmMembershipUpserted(FullDmChannelMembership {
        user,
        ..
    }) = &update
        && state.config.locality(&user.host).is_local()
        && queries::users::find_by_ref(&*state.db_pool, user.as_ref())
            .await?
            .is_none_or(|current| current.created_at != user.created_at)
    {
        log::warn!(
            "Ignored a membership from {sender} of an account that {} no longer names",
            user.as_ref(),
        );
        return Ok(());
    }
    match update {
        FederationWsUpdate::MembershipUpserted(membership) => {
            // Only local users' memberships, and the servers they are in, are
            // cached. Other users may not even have a user record here, but
            // members still hear about them.
            if state.config.locality(&membership.user.host).is_local() {
                let cached = membership.clone().into();
                // Together, so a membership that fails leaves no server
                let mut tx = state.db_pool.begin().await?;
                if !queries::memberships::accepts_remote(&mut tx, &cached)
                    .await?
                {
                    log::warn!(
                        "Ignored {}'s membership in {}, which they didn't ask for",
                        membership.user.as_ref(),
                        membership.server.to_ref(),
                    );
                    return Ok(());
                }
                queries::servers::upsert_remote(&mut *tx, &membership.server)
                    .await?;
                let inserted =
                    queries::memberships::insert_remote(&mut *tx, &cached)
                        .await?;
                tx.commit().await?;
                // The server's own updates reach only members cached here, so
                // a new member, such as its creator, may not have heard of it.
                if inserted {
                    let _ = state
                        .client_ws_manager
                        .send_update_to_users(
                            [&membership.user.as_ref()],
                            ClientWsUpdate::ServerUpserted(
                                membership.server.clone(),
                            ),
                        )
                        .await;
                    state.presence.joined(
                        membership.user.as_ref(),
                        membership.server.to_ref().into(),
                    );
                }
            } else {
                queries::servers::update_remote(
                    &state.db_pool,
                    &membership.server,
                )
                .await?;
            }
            fanout_remote_server_update(
                state,
                &membership.server.to_ref(),
                ClientWsUpdate::MembershipUpserted(membership),
            )
            .await?;
        }

        FederationWsUpdate::MembershipDeleted {
            server_ref,
            user_ref,
        } => {
            ops::memberships::forget_remote(state, server_ref, user_ref)
                .await?;
        }

        FederationWsUpdate::ServerMembersListed(members) => {
            ops::memberships::forget_unlisted(state, sender, &members).await?;
        }

        FederationWsUpdate::ServerUpserted(server) => {
            // Stale or uncached servers are not worth telling anyone about.
            if !queries::servers::update_remote(&state.db_pool, &server).await?
            {
                return Ok(());
            }
            fanout_remote_server_update(
                state,
                &server.to_ref(),
                ClientWsUpdate::ServerUpserted(server),
            )
            .await?;
        }

        FederationWsUpdate::ServerDeleted { server_ref } => {
            // Collected first, since cached memberships go with it, but told
            // last, so that a refetch doesn't find it
            let Some(targets) =
                queries::memberships::get_remote_server_members(
                    &state.db_pool,
                    &server_ref,
                )
                .await?
            else {
                return Ok(());
            };
            queries::servers::delete_remote(&state.db_pool, &server_ref)
                .await?;
            let _ = state
                .client_ws_manager
                .send_update_to_users(
                    targets,
                    ClientWsUpdate::ServerDeleted { server_ref },
                )
                .await;
        }

        FederationWsUpdate::ChannelUpserted(channel) => {
            fanout_remote_server_update(
                state,
                &channel.server_ref(),
                ClientWsUpdate::ChannelUpserted(channel),
            )
            .await?;
        }

        FederationWsUpdate::ChannelDeleted {
            server_ref,
            channel_id,
        } => {
            // Before telling clients, so that a refetch doesn't find them
            queries::read_positions::delete_remote_by_channel(
                &*state.db_pool,
                &server_ref,
                channel_id,
            )
            .await?;
            fanout_remote_server_update(
                state,
                &server_ref,
                ClientWsUpdate::ChannelDeleted {
                    server_ref: server_ref.clone(),
                    channel_id,
                },
            )
            .await?;
        }

        FederationWsUpdate::ThreadUpserted(thread) => {
            fanout_remote_server_update(
                state,
                &thread.server_ref(),
                ClientWsUpdate::ThreadUpserted(thread),
            )
            .await?;
        }

        FederationWsUpdate::ThreadDeleted {
            server_ref,
            channel_id,
            thread_id,
            text_channel_id,
        } => {
            // Before telling clients, so that a refetch doesn't find them
            queries::read_positions::delete_remote_by_thread(
                &*state.db_pool,
                &server_ref,
                thread_id,
            )
            .await?;
            fanout_remote_server_update(
                state,
                &server_ref,
                ClientWsUpdate::ThreadDeleted {
                    server_ref: server_ref.clone(),
                    channel_id,
                    thread_id,
                    text_channel_id,
                },
            )
            .await?;
        }

        FederationWsUpdate::MessageUpserted { owner, message } => {
            let host = message.host.clone();
            let latest = (message.text_channel_id, message.created_at);
            let update = ClientWsUpdate::MessageUpserted(message);
            match owner {
                TextChannelOwner::Server(server_id) => {
                    fanout_remote_server_update(
                        state,
                        &ServerRef::new(host, server_id),
                        update,
                    )
                    .await?;
                }
                TextChannelOwner::DmChannel(dm_channel_id) => {
                    ops::read_positions::note_remote_latest_messages(
                        state,
                        &host,
                        [latest],
                    )
                    .await;
                    fanout_remote_dm_channel_update(
                        state,
                        &DmChannelRef::new(host, dm_channel_id),
                        update,
                    )
                    .await?;
                }
            }
        }

        FederationWsUpdate::ReactionsUpdated(OwnedReactionsUpdate {
            owner,
            update,
        }) => {
            let host = update.text_channel_ref.host.clone();
            let members = queries::memberships::get_remote_members_of(
                &state.db_pool,
                &TextChannelOwnerRef::new(host, owner),
            )
            .await?;
            state
                .client_ws_manager
                .send_update_to_users(
                    members,
                    ClientWsUpdate::ReactionsUpdated(update),
                )
                .await;
        }

        FederationWsUpdate::AssetUrlsUpdated {
            host,
            owner,
            mut urls,
        } => {
            urls.asset_urls.retain(|url| {
                ops::assets::check_remote_url(state, &host, &url.url).is_ok()
            });
            let members = queries::memberships::get_remote_members_of(
                &state.db_pool,
                &TextChannelOwnerRef::new(host.clone(), owner),
            )
            .await?;
            state
                .client_ws_manager
                .send_update_to_users(
                    members,
                    ClientWsUpdate::AssetUrlsUpdated { host, urls },
                )
                .await;
        }

        FederationWsUpdate::ProfileUpserted(profile) => {
            let members = queries::memberships::get_remote_members_of(
                &state.db_pool,
                &TextChannelOwnerRef::new(profile.host.clone(), profile.owner),
            )
            .await?;
            state
                .client_ws_manager
                .send_update_to_users(
                    members,
                    ClientWsUpdate::ProfileUpserted(profile),
                )
                .await;
        }

        FederationWsUpdate::DmChannelUpserted(dm_channel) => {
            let dm_channel_ref = dm_channel.to_ref();
            // Announces the memberships a new DM channel was created with,
            // first so that they hear about it too. Later adds are announced
            // by their own `DmMembershipUpserted`.
            let joined = queries::dm_channels::announce_remote_founders(
                &state.db_pool,
                &dm_channel_ref,
            )
            .await?;
            // Its host stored them before announcing them, so only now does
            // it keep the statuses of their home hosts.
            for user_ref in joined {
                state
                    .presence
                    .joined(user_ref, dm_channel_ref.clone().into());
            }
            // Stale or uncached DM channels are not worth telling anyone
            // about.
            if !queries::dm_channels::update_remote(&state.db_pool, &dm_channel)
                .await?
            {
                return Ok(());
            }
            fanout_remote_dm_channel_update(
                state,
                &dm_channel_ref,
                ClientWsUpdate::DmChannelUpserted(dm_channel),
            )
            .await?;
        }

        FederationWsUpdate::DmChannelDeleted { dm_channel_ref } => {
            // As for servers
            let targets = queries::dm_channels::get_remote_members(
                &state.db_pool,
                &dm_channel_ref,
            )
            .await?;
            queries::dm_channels::delete_remote(
                &state.db_pool,
                &dm_channel_ref,
            )
            .await?;
            state.presence.left_remote(dm_channel_ref.clone().into());
            let _ = state
                .client_ws_manager
                .send_update_to_users(
                    targets,
                    ClientWsUpdate::DmChannelDeleted { dm_channel_ref },
                )
                .await;
        }

        FederationWsUpdate::DmMembershipUpserted(membership) => {
            // As for servers, only local users' memberships are cached.
            if state.config.locality(&membership.user.host).is_local() {
                // Only once newly announced, not for a role change
                if ops::dm_channels::store_cached(
                    state,
                    &[membership.clone().into()],
                    true,
                )
                .await?
                {
                    state.presence.joined(
                        membership.user.as_ref(),
                        membership.dm_channel.to_ref().into(),
                    );
                }
            } else {
                queries::dm_channels::update_remote(
                    &state.db_pool,
                    &membership.dm_channel,
                )
                .await?;
            }
            fanout_remote_dm_channel_update(
                state,
                &membership.dm_channel.to_ref(),
                ClientWsUpdate::DmMembershipUpserted(membership),
            )
            .await?;
        }

        FederationWsUpdate::DmMembershipDeleted {
            dm_channel_ref,
            user_ref,
        } => {
            ops::dm_channels::forget_remote(state, dm_channel_ref, user_ref)
                .await?;
        }

        FederationWsUpdate::DmMembersListed(members) => {
            ops::dm_channels::forget_unlisted(state, sender, &members).await?;
        }

        FederationWsUpdate::CachedUsersListed(cached) => {
            ops::users::correct_accounts(state, sender, &cached).await?;
            ops::federation::send_newer_users(state, sender, &cached).await?;
        }

        FederationWsUpdate::CachedStateListed(cached) => {
            ops::federation::send_newer(state, sender, &cached).await?;
        }

        FederationWsUpdate::LatestDmMessagesListed(latest) => {
            let latest = latest.into_iter().map(|(id, time)| (id, time.0));
            ops::read_positions::note_remote_latest_messages(
                state, sender, latest,
            )
            .await;
        }

        FederationWsUpdate::RemoteUserUpserted(user) => {
            ops::users::forget_other_account(state, &user.clone().into())
                .await?;
            state
                .actors
                .upsert_remote_user(user, Authorization::host())
                .await?;
        }

        FederationWsUpdate::RemoteUserDeleted(account) => {
            // Removes the record and its memberships, then tells clients.
            state
                .actors
                .delete_remote_user(account.clone(), Authorization::host())
                .await?;
            state.presence.left(account.user_ref);
        }

        FederationWsUpdate::PresenceStatusUpdated(status) => {
            state.presence.home_status_updated(status);
        }

        FederationWsUpdate::PresenceStatusesRelayed(relayed) => {
            state.presence.relayed(sender.clone(), relayed);
        }

        FederationWsUpdate::PresenceTypingUpdated(typing) => {
            state.presence.home_typing_updated(typing);
        }

        FederationWsUpdate::PresenceTypingRelayed(OwnedChannelTyping {
            owner,
            typing,
        }) => {
            state.presence.typing_relayed(owner, typing);
        }

        FederationWsUpdate::ReadPositionsSeeded {
            user_ref,
            read_positions,
        } => {
            ops::read_positions::store_seeded(
                state,
                sender,
                &user_ref,
                &read_positions,
            )
            .await?;
        }
    }
    Ok(())
}

/// Handle a federation websocket request.
pub(super) async fn handle_federation_request(
    state: &AppState,
    conn_id: ConnId,
    delegated_user_ref: Option<UserRef>,
    request: FederationWsRequest,
) -> ApiResult<FederationWsReply> {
    debug!("WS federation: request={:#?}", request);
    match request {
        FederationWsRequest::ConnectionState => {
            let state = match state
                .federation_ws_manager
                .authenticated_host(conn_id)
                .await
            {
                Some(host) => {
                    FederationWsConnectionState::Authenticated { host }
                }
                None => FederationWsConnectionState::Unauthenticated,
            };
            Ok(FederationWsReply::ConnectionState(state))
        }

        FederationWsRequest::UsersGetByRef { user_ref } => {
            // Peers ask a user's home host directly, so this never forwards
            // the request to yet another host.
            if state.config.locality(&user_ref.host).is_remote() {
                return Err(ApiError::NotFound);
            }
            let profile = ops::users::get_profile(state, user_ref).await?;
            Ok(FederationWsReply::UsersGetByRef(profile))
        }

        FederationWsRequest::MembershipsCreate { new_membership } => {
            let user = new_membership.user.clone();
            if state.config.locality(&user.host).is_local() {
                return Err(ApiError::BadRequest(
                    "User host in membership should not match local host"
                        .into(),
                ));
            }
            // The payload carries the user's profile, which only their home
            // host may provide
            let sender = state
                .federation_ws_manager
                .authenticated_host(conn_id)
                .await;
            if sender.as_ref() != Some(&user.host) {
                return Err(ApiError::AuthError(
                    "Peers may only add memberships for their own users".into(),
                ));
            }
            let new_membership =
                new_membership.with_host(state.config.public_host().clone());
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::memberships::auth::federated::create(user.as_ref()),
            )
            .await?;
            let membership = ops::memberships::create(
                state,
                &session,
                &new_membership,
                Some(&user),
            )
            .await?;
            Ok(FederationWsReply::MembershipsCreate(membership))
        }

        FederationWsRequest::MembershipsUpdate {
            server_id,
            user_ref,
            membership_update,
        } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::memberships::auth::federated::update(server_ref.clone()),
            )
            .await?;
            let membership = ops::memberships::update(
                state,
                &session,
                &server_ref,
                user_ref,
                membership_update,
            )
            .await?;
            Ok(FederationWsReply::MembershipsUpdate(membership))
        }

        FederationWsRequest::MembershipsUpdateProfile {
            server_id,
            user_ref,
            profile_update,
        } => {
            let server_ref = state.config.local_ref(server_id);
            let requirement = ops::memberships::auth::federated::update_profile(
                server_ref.clone(),
                user_ref.clone(),
            );
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let membership = ops::memberships::update_profile(
                state,
                &session,
                &server_ref,
                user_ref,
                profile_update,
            )
            .await?;
            Ok(FederationWsReply::MembershipsUpdateProfile(membership))
        }

        FederationWsRequest::MembershipsDelete {
            server_id,
            user_ref,
        } => {
            let server_ref = state.config.local_ref(server_id);
            let mut session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::memberships::auth::federated::delete(
                    server_ref.clone(),
                    user_ref.clone(),
                ),
            )
            .await?;
            ops::memberships::delete(
                state,
                &mut session,
                &server_ref,
                user_ref,
            )
            .await?;
            Ok(FederationWsReply::MembershipsDelete)
        }

        FederationWsRequest::MembershipsGetMembersByServer { server_id } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::look_up(state, &server_ref)
                    .await?,
            )
            .await?;
            let members = ops::memberships::get_members_by_server(
                state,
                &session,
                &server_ref,
            )
            .await?;
            Ok(FederationWsReply::MembershipsGetMembersByServer(members))
        }

        FederationWsRequest::MembershipsGetByUserAndServer {
            server_id,
            user_ref,
        } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::look_up(state, &server_ref)
                    .await?,
            )
            .await?;
            let member = ops::memberships::get_member_by_user_and_server(
                state,
                &session,
                &server_ref,
                user_ref,
            )
            .await?;
            Ok(FederationWsReply::MembershipsGetByUserAndServer(member))
        }

        FederationWsRequest::ServersCreate(new_server) => {
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::create(),
            )
            .await?;
            let server =
                ops::servers::create(state, &session, &new_server, None)
                    .await?;
            Ok(FederationWsReply::ServersCreate(server))
        }

        FederationWsRequest::ServersUpdate {
            server_id,
            server_update,
        } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::manage(server_ref.clone()),
            )
            .await?;
            let resource = ops::servers::update(
                state,
                &session,
                &server_ref,
                &server_update,
            )
            .await?;
            Ok(FederationWsReply::ServersUpdate(resource))
        }

        FederationWsRequest::ServersDelete { server_id } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::delete(server_ref.clone()),
            )
            .await?;
            ops::servers::delete(state, &session, &server_ref).await?;
            Ok(FederationWsReply::ServersDelete)
        }

        FederationWsRequest::InvitesCreate {
            server_id,
            new_invite,
        } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::manage(server_ref.clone()),
            )
            .await?;
            let value =
                ops::invites::create(state, &session, &server_ref, new_invite)
                    .await?;
            Ok(FederationWsReply::InvitesCreate(value))
        }

        FederationWsRequest::InvitesGetByServer {
            server_id,
            include_spent,
        } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::manage(server_ref.clone()),
            )
            .await?;
            let value = ops::invites::get_by_server(
                state,
                &session,
                &server_ref,
                include_spent,
            )
            .await?;
            Ok(FederationWsReply::InvitesGetByServer(value))
        }

        FederationWsRequest::InvitesUpdate {
            server_id,
            invite_code,
            invite_update,
        } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::manage(server_ref.clone()),
            )
            .await?;
            let value = ops::invites::update(
                state,
                &session,
                &server_ref,
                invite_code,
                invite_update,
            )
            .await?;
            Ok(FederationWsReply::InvitesUpdate(value))
        }

        FederationWsRequest::InvitesRevoke {
            server_id,
            invite_code,
        } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::manage(server_ref.clone()),
            )
            .await?;
            let value =
                ops::invites::revoke(state, &session, &server_ref, invite_code)
                    .await?;
            Ok(FederationWsReply::InvitesRevoke(value))
        }

        FederationWsRequest::BansCreate { server_id, target } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::manage(server_ref.clone()),
            )
            .await?;
            let value =
                ops::bans::create(state, &session, &server_ref, target).await?;
            Ok(FederationWsReply::BansCreate(value))
        }

        FederationWsRequest::BansGetByServer { server_id } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::manage(server_ref.clone()),
            )
            .await?;
            let value =
                ops::bans::get_by_server(state, &session, &server_ref).await?;
            Ok(FederationWsReply::BansGetByServer(value))
        }

        FederationWsRequest::BansDelete { server_id, target } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::manage(server_ref.clone()),
            )
            .await?;
            ops::bans::delete(state, &session, &server_ref, target).await?;
            Ok(FederationWsReply::BansDelete)
        }

        FederationWsRequest::ServersGetPreview {
            server_id,
            invite_code,
        } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::get_preview(),
            )
            .await?;
            let server = ops::servers::get_preview(
                state,
                &session,
                &server_ref,
                invite_code.as_deref(),
            )
            .await?;
            Ok(FederationWsReply::ServersGetPreview(server))
        }

        FederationWsRequest::ServersGetAll => {
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::get_preview(),
            )
            .await?;
            let servers =
                ops::servers::get_all(state, Some(&session), None).await?;
            Ok(FederationWsReply::ServersGetAll(servers))
        }

        FederationWsRequest::ServersGetById { server_id } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::look_up(state, &server_ref)
                    .await?,
            )
            .await?;
            let server =
                ops::servers::get_by_id(state, &session, &server_ref).await?;
            Ok(FederationWsReply::ServersGetById(server))
        }

        FederationWsRequest::ServersGetWithChannels { server_id } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::get_with_channels(
                    server_ref.clone(),
                ),
            )
            .await?;
            let server_with_channels =
                ops::servers::get_with_channels(state, &session, &server_ref)
                    .await?;
            Ok(FederationWsReply::ServersGetWithChannels(
                server_with_channels,
            ))
        }

        FederationWsRequest::ServersGetJoined => {
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::servers::auth::federated::get_joined(),
            )
            .await?;
            let servers =
                ops::servers::get_joined(state, &session, None).await?;
            Ok(FederationWsReply::ServersGetJoined(servers))
        }

        FederationWsRequest::ChannelsCreate {
            server_id,
            new_channel,
        } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::channels::auth::federated::create(server_ref.clone()),
            )
            .await?;
            let channel = ops::channels::create(
                state,
                &session,
                &server_ref,
                &new_channel,
            )
            .await?;
            Ok(FederationWsReply::ChannelsCreate(channel))
        }

        FederationWsRequest::ChannelsGetAll => {
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::channels::auth::federated::get_all(),
            )
            .await?;
            let channels =
                ops::channels::get_all(state, &session, None).await?;
            Ok(FederationWsReply::ChannelsGetAll(channels))
        }

        FederationWsRequest::ChannelsGetByServer { server_id } => {
            let server_ref = state.config.local_ref(server_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::channels::auth::federated::get_by_server(
                    server_ref.clone(),
                ),
            )
            .await?;
            let channels =
                ops::channels::get_by_server(state, &session, &server_ref)
                    .await?;
            Ok(FederationWsReply::ChannelsGetByServer(channels))
        }

        FederationWsRequest::ChannelsGetById { channel_id } => {
            let requirement =
                ops::channels::auth::federated::get_by_id(state, channel_id)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let channel = ops::channels::get_by_id(
                state,
                &session,
                &state.config.local_ref(channel_id),
            )
            .await?;
            Ok(FederationWsReply::ChannelsGetById(channel))
        }

        FederationWsRequest::ChannelsUpdate {
            channel_id,
            channel_update,
        } => {
            let requirement =
                ops::channels::auth::federated::update(state, channel_id)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let resource = ops::channels::update(
                state,
                &session,
                &state.config.local_ref(channel_id),
                &channel_update,
            )
            .await?;
            Ok(FederationWsReply::ChannelsUpdate(resource))
        }

        FederationWsRequest::ChannelsGetDocument { channel_id } => {
            let requirement =
                ops::channels::auth::federated::get_by_id(state, channel_id)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let document = ops::channels::get_document(
                state,
                &session,
                &state.config.local_ref(channel_id),
            )
            .await?;
            Ok(FederationWsReply::ChannelsGetDocument(document))
        }

        FederationWsRequest::ChannelsUpdateDocument {
            channel_id,
            document_update,
        } => {
            let requirement =
                ops::channels::auth::federated::update(state, channel_id)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let document = ops::channels::update_document(
                state,
                &session,
                &state.config.local_ref(channel_id),
                &document_update,
            )
            .await?;
            Ok(FederationWsReply::ChannelsUpdateDocument(document))
        }

        FederationWsRequest::ChannelsDelete { channel_id } => {
            let requirement =
                ops::channels::auth::federated::delete(state, channel_id)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            ops::channels::delete(
                state,
                &session,
                &state.config.local_ref(channel_id),
            )
            .await?;
            Ok(FederationWsReply::ChannelsDelete)
        }

        FederationWsRequest::ChannelsMove {
            channel_id,
            channel_move,
        } => {
            let requirement =
                ops::channels::auth::federated::move_channel(state, channel_id)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let channels = ops::channels::move_channel(
                state,
                &session,
                &state.config.local_ref(channel_id),
                &channel_move,
            )
            .await?;
            Ok(FederationWsReply::ChannelsMove(channels))
        }

        FederationWsRequest::ProfilesCreate { owner, new_profile } => {
            let owner_ref = state.config.local_ref(owner);
            let requirement =
                ops::profiles::auth::federated::create(&owner_ref);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let profile = ops::profiles::create(
                state,
                &session,
                &owner_ref,
                &new_profile,
            )
            .await?;
            Ok(FederationWsReply::ProfilesCreate(profile))
        }

        FederationWsRequest::ProfilesGetById { profile_id } => {
            let profile_ref = state.config.local_ref(profile_id);
            let requirement =
                ops::profiles::auth::federated::get_by_ref(state, &profile_ref)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let profile =
                ops::profiles::get_by_ref(state, &session, &profile_ref)
                    .await?;
            Ok(FederationWsReply::ProfilesGetById(profile))
        }

        FederationWsRequest::ProfilesUpdate {
            profile_id,
            profile_update,
        } => {
            let profile_ref = state.config.local_ref(profile_id);
            let requirement =
                ops::profiles::auth::federated::update(state, &profile_ref)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let profile = ops::profiles::update(
                state,
                &session,
                &profile_ref,
                profile_update,
            )
            .await?;
            Ok(FederationWsReply::ProfilesUpdate(profile))
        }

        FederationWsRequest::AssetsCreate {
            text_channel_id,
            new_asset,
        } => {
            let requirement =
                ops::assets::auth::federated::create(state, text_channel_id)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let upload = ops::assets::create(
                state,
                &session,
                &state.config.local_ref(text_channel_id),
                &new_asset,
            )
            .await?;
            Ok(FederationWsReply::AssetsCreate(upload))
        }

        FederationWsRequest::AssetsComplete { asset_id } => {
            let requirement =
                ops::assets::auth::federated::manage(state, asset_id).await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let asset = ops::assets::complete(
                state,
                &session,
                &state.config.local_ref(asset_id),
            )
            .await?;
            Ok(FederationWsReply::AssetsComplete(asset))
        }

        FederationWsRequest::AssetsDelete { asset_id } => {
            let requirement =
                ops::assets::auth::federated::manage(state, asset_id).await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            ops::assets::delete(
                state,
                &session,
                &state.config.local_ref(asset_id),
            )
            .await?;
            Ok(FederationWsReply::AssetsDelete)
        }

        FederationWsRequest::AssetsGetUrls {
            asset_ids,
            download,
        } => {
            let requirement = ops::assets::auth::federated::get_urls();
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let urls = ops::assets::get_urls(
                state,
                &session,
                state.config.public_host(),
                &asset_ids,
                download,
            )
            .await?;
            Ok(FederationWsReply::AssetsGetUrls(urls))
        }

        FederationWsRequest::MessagesCreate {
            text_channel_id,
            new_message,
        } => {
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                Requirement::Federation,
            )
            .await?;
            let message = ops::messages::create(
                state,
                &session,
                &state.config.local_ref(text_channel_id),
                &new_message,
            )
            .await?;
            Ok(FederationWsReply::MessagesCreate(message))
        }

        FederationWsRequest::MessagesGetByTextChannel {
            text_channel_id,
            page,
        } => {
            let requirement =
                ops::messages::auth::federated::get_by_text_channel(
                    state,
                    text_channel_id,
                )
                .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let messages = ops::messages::get_by_text_channel(
                state,
                &session,
                &state.config.local_ref(text_channel_id),
                page,
            )
            .await?;
            Ok(FederationWsReply::MessagesGetByTextChannel(messages))
        }

        FederationWsRequest::MessagesGetById { message_id } => {
            let requirement =
                ops::messages::auth::federated::get_by_id(state, message_id)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let message = ops::messages::get_by_id(
                state,
                &session,
                &state.config.local_ref(message_id),
            )
            .await?;
            Ok(FederationWsReply::MessagesGetById(message))
        }

        FederationWsRequest::MessagesUpdate {
            message_id,
            message_update,
        } => {
            let location = queries::messages::get_location(
                &state.db_pool,
                state.config.public_host(),
                message_id,
            )
            .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::messages::auth::federated::update(&location),
            )
            .await?;
            let resource = ops::messages::update(
                state,
                &session,
                &message_update,
                ops::messages::MessageTarget::Local(location),
            )
            .await?;
            Ok(FederationWsReply::MessagesUpdate(resource))
        }

        FederationWsRequest::MessagesDelete { message_id } => {
            let location = queries::messages::get_location(
                &state.db_pool,
                state.config.public_host(),
                message_id,
            )
            .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::messages::auth::federated::delete(&location),
            )
            .await?;
            let message = ops::messages::delete(
                state,
                &session,
                ops::messages::MessageTarget::Local(location),
            )
            .await?;
            Ok(FederationWsReply::MessagesDelete(message))
        }

        FederationWsRequest::ReactionsCreate { message_id, emoji } => {
            let location = queries::messages::get_location(
                &state.db_pool,
                state.config.public_host(),
                message_id,
            )
            .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::reactions::auth::federated::set(&location),
            )
            .await?;
            let reactions = ops::reactions::set(
                state,
                &session,
                ops::messages::MessageTarget::Local(location),
                emoji,
                true,
            )
            .await?;
            Ok(FederationWsReply::ReactionsCreate(reactions))
        }

        FederationWsRequest::ReactionsDelete { message_id, emoji } => {
            let location = queries::messages::get_location(
                &state.db_pool,
                state.config.public_host(),
                message_id,
            )
            .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::reactions::auth::federated::set(&location),
            )
            .await?;
            let reactions = ops::reactions::set(
                state,
                &session,
                ops::messages::MessageTarget::Local(location),
                emoji,
                false,
            )
            .await?;
            Ok(FederationWsReply::ReactionsDelete(reactions))
        }

        FederationWsRequest::DmChannelsCreate(new_dm_channel) => {
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::dm_channels::auth::federated::create(),
            )
            .await?;
            let dm_channel = ops::dm_channels::create(
                state,
                &session,
                &new_dm_channel,
                None,
            )
            .await?;
            Ok(FederationWsReply::DmChannelsCreate(dm_channel))
        }

        FederationWsRequest::DmChannelsGetById { dm_channel_id } => {
            let dm_channel_ref = state.config.local_ref(dm_channel_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::dm_channels::auth::federated::get_by_id(
                    dm_channel_ref.clone(),
                ),
            )
            .await?;
            let dm_channel =
                ops::dm_channels::get_by_id(state, &session, &dm_channel_ref)
                    .await?;
            Ok(FederationWsReply::DmChannelsGetById(dm_channel))
        }

        FederationWsRequest::DmChannelsUpdate {
            dm_channel_id,
            dm_channel_update,
        } => {
            let dm_channel_ref = state.config.local_ref(dm_channel_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::dm_channels::auth::federated::update(
                    dm_channel_ref.clone(),
                ),
            )
            .await?;
            let dm_channel = ops::dm_channels::update(
                state,
                &session,
                &dm_channel_ref,
                &dm_channel_update,
            )
            .await?;
            Ok(FederationWsReply::DmChannelsUpdate(dm_channel))
        }

        FederationWsRequest::DmMembershipsGetMembersByDmChannel {
            dm_channel_id,
        } => {
            let dm_channel_ref = state.config.local_ref(dm_channel_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::dm_channels::auth::federated::get_members(
                    dm_channel_ref.clone(),
                ),
            )
            .await?;
            let members =
                ops::dm_channels::get_members(state, &session, &dm_channel_ref)
                    .await?;
            Ok(FederationWsReply::DmMembershipsGetMembersByDmChannel(
                members,
            ))
        }

        FederationWsRequest::DmMembershipsCreate {
            dm_channel_id,
            user_ref,
            role,
        } => {
            let new_membership = NewDmChannelMembership {
                dm_channel_ref: state.config.local_ref(dm_channel_id),
                user_ref,
                role,
            };
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::dm_channels::auth::federated::create_membership(
                    &new_membership,
                ),
            )
            .await?;
            let membership = ops::dm_channels::create_membership(
                state,
                &session,
                &new_membership,
            )
            .await?;
            Ok(FederationWsReply::DmMembershipsCreate(membership))
        }

        FederationWsRequest::DmMembershipsUpdate {
            dm_channel_id,
            user_ref,
            membership_update,
        } => {
            let dm_channel_ref = state.config.local_ref(dm_channel_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::dm_channels::auth::federated::update_membership(
                    dm_channel_ref.clone(),
                ),
            )
            .await?;
            let membership = ops::dm_channels::update_membership(
                state,
                &session,
                &dm_channel_ref,
                user_ref,
                membership_update,
            )
            .await?;
            Ok(FederationWsReply::DmMembershipsUpdate(membership))
        }

        FederationWsRequest::DmMembershipsDelete {
            dm_channel_id,
            user_ref,
        } => {
            let dm_channel_ref = state.config.local_ref(dm_channel_id);
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::dm_channels::auth::federated::delete(
                    dm_channel_ref.clone(),
                    user_ref.clone(),
                ),
            )
            .await?;
            ops::dm_channels::delete_membership(
                state,
                &session,
                &dm_channel_ref,
                &user_ref,
            )
            .await?;
            Ok(FederationWsReply::DmMembershipsDelete)
        }

        FederationWsRequest::DmMembershipsCache(memberships) => {
            authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::dm_channels::auth::federated::cache(),
            )
            .await?;
            let sender = state
                .federation_ws_manager
                .authenticated_host(conn_id)
                .await
                .ok_or_else(|| {
                    ApiError::AuthError("Only peers add DM channels".into())
                })?;
            ops::dm_channels::cache(state, &sender, &memberships).await?;
            Ok(FederationWsReply::DmMembershipsCache)
        }

        FederationWsRequest::ThreadsCreate {
            channel_id,
            new_thread,
        } => {
            let requirement =
                ops::threads::auth::federated::create(state, channel_id)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let created = ops::threads::create(
                state,
                &session,
                &state.config.local_ref(channel_id),
                &new_thread,
            )
            .await?;
            Ok(FederationWsReply::ThreadsCreate(Box::new(created)))
        }

        FederationWsRequest::ThreadsGetByServer { server_id } => {
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::threads::auth::federated::get_by_server(state, server_id),
            )
            .await?;
            let threads = ops::threads::get_by_server(
                state,
                &session,
                &state.config.local_ref(server_id),
            )
            .await?;
            Ok(FederationWsReply::ThreadsGetByServer(threads))
        }

        FederationWsRequest::ThreadsGetByChannel {
            channel_id,
            page,
            read_positions,
        } => {
            check_position_times(
                read_positions.as_deref().unwrap_or_default(),
            )?;
            let requirement =
                ops::channels::auth::federated::get_by_id(state, channel_id)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let page = ops::threads::get_by_channel(
                state,
                &session,
                &state.config.local_ref(channel_id),
                &page,
                read_positions,
            )
            .await?;
            Ok(FederationWsReply::ThreadsGetByChannel(page))
        }

        FederationWsRequest::ThreadsGetById { thread_id } => {
            let requirement =
                ops::threads::auth::federated::get_by_id(state, thread_id)
                    .await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let thread = ops::threads::get_by_id(
                state,
                &session,
                &state.config.local_ref(thread_id),
            )
            .await?;
            Ok(FederationWsReply::ThreadsGetById(thread))
        }

        FederationWsRequest::ThreadsUpdate {
            thread_id,
            thread_update,
        } => {
            let requirement =
                ops::threads::auth::federated::update(state, thread_id).await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let thread = ops::threads::update(
                state,
                &session,
                &state.config.local_ref(thread_id),
                &thread_update,
            )
            .await?;
            Ok(FederationWsReply::ThreadsUpdate(thread))
        }

        FederationWsRequest::ThreadsDelete { thread_id } => {
            let requirement =
                ops::threads::auth::federated::delete(state, thread_id).await?;
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            ops::threads::delete(
                state,
                &session,
                &state.config.local_ref(thread_id),
            )
            .await?;
            Ok(FederationWsReply::ThreadsDelete)
        }

        FederationWsRequest::ReadPositionsLocate { message_id } => {
            let requirement =
                ops::read_positions::auth::federated::locate(state, message_id)
                    .await?;
            authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                requirement,
            )
            .await?;
            let position = queries::read_positions::locate(
                &*state.db_pool,
                state.config.public_host(),
                message_id,
            )
            .await?;
            Ok(FederationWsReply::ReadPositionsLocate(position))
        }

        FederationWsRequest::ReadPositionsGetSummaries {
            read_positions,
            text_channel_id,
        } => {
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::read_positions::auth::federated::get_for_member(),
            )
            .await?;
            let user_ref = session.user_ref.ok_or_else(|| {
                ApiError::BadRequest(
                    "Read positions are only summarized for a delegated user"
                        .into(),
                )
            })?;
            check_position_times(&read_positions)?;
            let summaries = queries::read_positions::get_summaries(
                &*state.db_pool,
                state.config.public_host(),
                &user_ref,
                &read_positions,
                text_channel_id,
            )
            .await?;
            Ok(FederationWsReply::ReadPositionsGetSummaries(summaries))
        }

        FederationWsRequest::ReadPositionsGetLatest { before } => {
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                ops::read_positions::auth::federated::get_for_member(),
            )
            .await?;
            let user_ref = session.user_ref.ok_or_else(|| {
                ApiError::BadRequest(
                    "Latest messages are only given for a delegated user"
                        .into(),
                )
            })?;
            if !db::is_storable(before) {
                return Err(ApiError::BadRequest(
                    "`before` must be to the microsecond, within years 0 to 9999 in UTC".into(),
                ));
            }
            let positions = queries::read_positions::latest_by_member(
                &*state.db_pool,
                state.config.public_host(),
                &user_ref,
                before,
            )
            .await?;
            Ok(FederationWsReply::ReadPositionsGetLatest(positions))
        }

        FederationWsRequest::PresenceStatusesGet {
            server_ids,
            dm_channel_ids,
        } => {
            let session = authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                Requirement::Federation,
            )
            .await?;
            let user_ref = session.user_ref.ok_or_else(|| {
                ApiError::BadRequest(
                    "Presence statuses are only sent for a delegated user"
                        .into(),
                )
            })?;
            let owners = presence::requested_owners(server_ids, dm_channel_ids);
            let statuses = state.presence.statuses(user_ref, owners).await?;
            Ok(FederationWsReply::PresenceStatusesGet(statuses))
        }

        FederationWsRequest::PresenceTypingGet => {
            authorize_federation(
                state,
                conn_id,
                delegated_user_ref,
                Requirement::Federation,
            )
            .await?;
            let host = state
                .federation_ws_manager
                .authenticated_host(conn_id)
                .await
                .ok_or_else(|| {
                    ApiError::AuthError("Typing is only sent to peers".into())
                })?;
            let snapshot = state.presence.typing_snapshot(host).await?;
            Ok(FederationWsReply::PresenceTypingGet(snapshot))
        }
    }
}
