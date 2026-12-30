use std::collections::{HashMap, HashSet};

use runelink_types::{
    host::Host,
    profile::ProfileUpdate,
    server::{
        FullServerMembership, NewServerMembership, ServerId, ServerMember,
        ServerMembership, ServerMembershipUpdate, ServerRef,
    },
    user::{User, UserRef},
    ws::{ClientWsUpdate, FederationWsReply, FederationWsRequest},
};

use super::{federation, users};
use crate::{
    admission,
    auth::Session,
    config::Locality,
    error::{ApiError, ApiResult},
    queries,
    state::AppState,
};

/// Add a user to a server.
pub async fn create(
    state: &AppState,
    session: &Session,
    new_membership: &NewServerMembership,
    remote_user: Option<&User>,
) -> ApiResult<FullServerMembership> {
    // If this membership is for a remote server, proxy via federation and cache locally.
    if let Locality::Remote(host) =
        state.config.locality(&new_membership.server_ref.host)
    {
        let NewServerMembership {
            user_ref,
            server_ref,
            ..
        } = new_membership;
        if session.user_ref.as_ref() != Some(user_ref) {
            return Err(ApiError::BadRequest(
                "Users can only join servers of other hosts themselves".into(),
            ));
        }
        let user = users::get_by_ref(state, user_ref.clone()).await?;
        // The peer's update for this change, which arrives before the reply,
        // is what caches it here, and is only accepted because of this.
        let pending_id = queries::memberships::insert_pending_join(
            &*state.db_pool,
            user_ref,
            host,
            Some(server_ref.id),
        )
        .await?;
        let created = federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::MembershipsCreate {
                new_membership: new_membership.clone().as_full(user),
            },
            FederationWsReply::MembershipsCreate(membership) => membership
        );
        // After other errors, such as a timeout, they may have joined.
        if matches!(
            created,
            Err(ApiError::Forbidden(_)
                | ApiError::BadRequest(_)
                | ApiError::InvalidField { .. }
                | ApiError::NotFound)
        ) {
            queries::memberships::delete_pending_join(
                &*state.db_pool,
                pending_id,
            )
            .await?;
        }
        return created;
    }
    let is_own = session.user_ref.as_ref() == Some(&new_membership.user_ref);
    if !is_own
        && state
            .config
            .locality(&new_membership.user_ref.host)
            .is_remote()
    {
        return Err(ApiError::BadRequest(
            "Users of other hosts can only join servers themselves".into(),
        ));
    }

    // Host admins may also add themselves this way.
    let by_host_admin = !is_own
        || users::is_host_admin(state, &new_membership.user_ref).await?;

    // Fetching a remote user waits on the network, so it stays out of the actor.
    let remote_user = if state
        .config
        .locality(&new_membership.user_ref.host)
        .is_remote()
    {
        let remote_user = match remote_user {
            Some(user) => user.clone(),
            // Queued after the lookup, so later requests from the same
            // connection wait for it rather than overtaking the membership.
            None => {
                admission::hold(users::get_by_ref(
                    state,
                    new_membership.user_ref.clone(),
                ))
                .await?
            }
        };
        if remote_user.as_ref() != new_membership.user_ref {
            return Err(ApiError::BadRequest(
                "User payload does not match membership user_ref".into(),
            ));
        }
        Some(remote_user)
    } else {
        None
    };
    let membership = state
        .actors
        .create_membership(
            new_membership.clone(),
            remote_user,
            by_host_admin,
            session.authorization(),
        )
        .await?;
    state
        .presence
        .joined(membership.user.as_ref(), membership.server.to_ref().into());
    Ok(membership)
}

/// Change a server member's role.
pub async fn update(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
    user_ref: UserRef,
    membership_update: ServerMembershipUpdate,
) -> ApiResult<FullServerMembership> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            state
                .actors
                .update_membership(
                    server_ref.id,
                    user_ref,
                    membership_update,
                    session.authorization(),
                )
                .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::MembershipsUpdate {
                server_id: server_ref.id,
                user_ref,
                membership_update,
            },
            FederationWsReply::MembershipsUpdate(membership) => membership
        ),
    }
}

/// Change a member's server profile.
pub async fn update_profile(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
    user_ref: UserRef,
    profile_update: ProfileUpdate,
) -> ApiResult<FullServerMembership> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            state
                .actors
                .update_member_profile(
                    server_ref.id,
                    user_ref,
                    profile_update,
                    session.authorization(),
                )
                .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::MembershipsUpdateProfile {
                server_id: server_ref.id,
                user_ref,
                profile_update,
            },
            FederationWsReply::MembershipsUpdateProfile(membership) => {
                membership
            }
        ),
    }
}

/// Get all members of a server.
pub async fn get_members_by_server(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
) -> ApiResult<Vec<ServerMember>> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            let members = queries::memberships::get_members_by_server(
                &state.db_pool,
                server_ref.id,
            )
            .await?;
            Ok(members)
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::MembershipsGetMembersByServer {
                server_id: server_ref.id,
            },
            FederationWsReply::MembershipsGetMembersByServer(members) => members
        ),
    }
}

/// Get a specific server member.
pub async fn get_member_by_user_and_server(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
    user_ref: UserRef,
) -> ApiResult<ServerMember> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            let member =
                queries::memberships::get_local_member_by_user_and_server(
                    &*state.db_pool,
                    server_ref.id,
                    user_ref,
                )
                .await?;
            Ok(member)
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::MembershipsGetByUserAndServer {
                server_id: server_ref.id,
                user_ref,
            },
            FederationWsReply::MembershipsGetByUserAndServer(member) => member
        ),
    }
}

/// Get all server memberships for a user, on every host, in the user's order.
pub async fn get_by_user(
    state: &AppState,
    user_ref: UserRef,
) -> ApiResult<Vec<ServerMembership>> {
    let memberships = queries::memberships::get_by_user(
        &state.db_pool,
        &state.config,
        user_ref,
    )
    .await?;
    Ok(memberships)
}

/// Delete a server membership.
pub async fn delete(
    state: &AppState,
    session: &mut Session,
    server_ref: &ServerRef,
    user_ref: UserRef,
) -> ApiResult<()> {
    // For local servers too, whose actor needs to know who is leaving
    if session.user_ref.is_none() {
        return Err(ApiError::Forbidden("Only users can leave servers".into()));
    }

    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            state
                .actors
                .delete_membership(
                    server_ref.id,
                    user_ref.clone(),
                    session.authorization(),
                )
                .await?;
            state.presence.left(user_ref);
            Ok(())
        }
        // The peer's update for this change removes it from the cache.
        Locality::Remote(host) => {
            federation::request!(
                state,
                host,
                Some(&*session),
                FederationWsRequest::MembershipsDelete {
                    server_id: server_ref.id,
                    user_ref: user_ref.clone(),
                },
                FederationWsReply::MembershipsDelete => ()
            )
        }
    }
}

/// Remove a user of any host from a cached server of another host, and tell its
/// local members.
pub async fn forget_remote(
    state: &AppState,
    server_ref: ServerRef,
    user_ref: UserRef,
) -> ApiResult<()> {
    // Collected first, so that a local user who left hears about it, but not one
    // who only has the name of an earlier member.
    let Some(targets) = queries::memberships::get_remote_server_members(
        &state.db_pool,
        &server_ref,
    )
    .await?
    else {
        return Ok(());
    };
    match queries::memberships::delete_remote(
        &state.db_pool,
        &server_ref,
        user_ref.clone(),
    )
    .await
    {
        // Not cached here, as for other hosts' users
        Ok(()) | Err(ApiError::NotFound) => {}
        Err(error) => return Err(error),
    }
    let _ = state
        .client_ws_manager
        .send_update_to_users(
            targets,
            ClientWsUpdate::MembershipDeleted {
                server_ref,
                user_ref,
            },
        )
        .await;
    Ok(())
}

/// Forget the cached memberships in `host`'s servers that aren't among the
/// `members` it listed, which ended without this host hearing, and then its
/// servers that nobody here is in.
pub async fn forget_unlisted(
    state: &AppState,
    host: &Host,
    members: &HashMap<ServerId, HashSet<String>>,
) -> ApiResult<()> {
    let cached =
        queries::memberships::get_remote_on(&*state.db_pool, host).await?;
    for (server_id, user_ref) in cached {
        let is_listed = members
            .get(&server_id)
            .is_some_and(|names| names.contains(&user_ref.name));
        if !is_listed {
            let server_ref = ServerRef::new(host.clone(), server_id);
            forget_remote(state, server_ref, user_ref).await?;
        }
    }
    queries::servers::delete_unused_remote(&state.db_pool, host).await
}

/// Auth requirements for membership operations.
pub mod auth {
    use super::*;
    use crate::auth::Requirement as Req;
    use crate::{and, or};

    /// Users join servers themselves, and host admins add their host's users.
    /// The server's actor checks that joining is allowed.
    pub fn create(new_membership: &NewServerMembership) -> Req {
        Req::User(new_membership.user_ref.clone())
            .or_admin()
            .client_only()
    }

    /// Only the user themself, since this includes private servers.
    pub fn get_by_user(user_ref: UserRef) -> Req {
        Req::User(user_ref).or_admin().client_only()
    }

    pub fn update(server_ref: ServerRef) -> Req {
        Req::ServerAdmin(server_ref).or_admin().client_only()
    }

    /// Only the member themself.
    pub fn update_profile(server_ref: ServerRef, user_ref: UserRef) -> Req {
        and!(Req::User(user_ref), Req::ServerMember(server_ref)).client_only()
    }

    pub fn delete(server_ref: &ServerRef, user_ref: UserRef) -> Req {
        or!(Req::User(user_ref), Req::ServerAdmin(server_ref.clone()))
            .or_admin()
            .client_only()
    }

    pub mod federated {
        use super::*;

        pub fn create(user_ref: UserRef) -> Req {
            // Not `Req::User`, which needs the user to exist locally
            Req::FederatedUser(user_ref).federated_only()
        }

        pub fn update(server_ref: ServerRef) -> Req {
            Req::ServerAdmin(server_ref).federated_only()
        }

        pub fn update_profile(server_ref: ServerRef, user_ref: UserRef) -> Req {
            and!(Req::FederatedUser(user_ref), Req::ServerMember(server_ref))
                .federated_only()
        }

        pub fn delete(server_ref: ServerRef, user_ref: UserRef) -> Req {
            or!(Req::FederatedUser(user_ref), Req::ServerAdmin(server_ref))
                .federated_only()
        }
    }
}
