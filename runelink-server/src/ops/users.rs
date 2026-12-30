use runelink_client::validation::validate_username;
use std::collections::HashMap;

use runelink_types::{
    host::Host,
    invite::Timestamp,
    user::{NewUser, User, UserAccount, UserProfile, UserRef, UserUpdate},
    ws::{FederationWsReply, FederationWsRequest, FederationWsUpdate},
};

use super::federation;
use crate::{
    auth::{Authorization, Session},
    error::{ApiError, ApiResult},
    queries,
    state::AppState,
};

/// Create a new user on this host, without a way to log in. Signup creates
/// users with passwords.
pub async fn create(
    state: &AppState,
    session: &Session,
    new_user: NewUser,
) -> ApiResult<User> {
    if state.config.locality(&new_user.host).is_remote() {
        return Err(ApiError::BadRequest(
            "Users can only be created for this host".into(),
        ));
    }
    let name = validate_username(&new_user.name)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let new_user = NewUser {
        name,
        // This host's own name, however the request spelled it
        host: state.config.public_host().clone(),
        ..new_user
    };
    state
        .actors
        .create_user(new_user, None, session.authorization())
        .await
}

/// List every user this host knows.
pub async fn get_all(state: &AppState) -> ApiResult<Vec<User>> {
    queries::users::get_all(&state.db_pool).await
}

/// Find a user by UserRef (public).
pub async fn get_by_ref(
    state: &AppState,
    user_ref: UserRef,
) -> ApiResult<User> {
    Ok(get_profile(state, user_ref).await?.user)
}

/// Find a user with their profile, which only their home host has (public).
pub async fn get_profile(
    state: &AppState,
    user_ref: UserRef,
) -> ApiResult<UserProfile> {
    if state.config.locality(&user_ref.host).is_local() {
        queries::users::get_profile(&*state.db_pool, user_ref).await
    } else {
        let host = user_ref.host.clone();
        let profile = federation::request!(
            state,
            &host,
            None,
            FederationWsRequest::UsersGetByRef {
                user_ref: user_ref.clone()
            },
            FederationWsReply::UsersGetByRef(profile) => profile
        )?;
        if profile.user.as_ref() != user_ref {
            return Err(ApiError::BadRequest(format!(
                "{host} returned another user than {user_ref}"
            )));
        }
        forget_other_account(state, &profile.user.clone().into()).await?;
        Ok(profile)
    }
}

/// Delete what this host holds for a remote user, as when it is told of their
/// deletion, unless it is of `account`, which their home host says is the
/// current one. Someone else may have taken the name without this host hearing
/// of the deletion, so this comes before anything that trusts the stored
/// memberships. Both dates are the home host's, so they compare exactly.
pub async fn forget_other_account(
    state: &AppState,
    account: &UserAccount,
) -> ApiResult<()> {
    let user_ref = &account.user_ref;
    let stored =
        queries::users::find_by_ref(&*state.db_pool, user_ref.clone()).await?;
    if let Some(stored) = stored
        && stored.created_at != account.created_at
    {
        state
            .actors
            .delete_remote_user(stored.into(), Authorization::host())
            .await?;
        state.presence.left(user_ref.clone());
    }
    Ok(())
}

/// Tell a peer which of the accounts it listed this host has deleted, in case
/// it didn't hear. This only clears what it still shows of them, as
/// [`forget_other_account`] is what keeps it from others. It isn't told of
/// accounts this host merely lacks, which may be because its database was
/// replaced.
pub async fn correct_accounts(
    state: &AppState,
    peer: &Host,
    accounts: HashMap<String, Timestamp>,
) -> ApiResult<()> {
    let host = state.config.public_host();
    let deleted =
        queries::users::get_deleted(&*state.db_pool, host, accounts).await?;
    for account in deleted {
        state
            .federation_ws_manager
            .send_update_if_connected(
                peer,
                FederationWsUpdate::RemoteUserDeleted(account),
            )
            .await;
    }
    Ok(())
}

/// Change a user, which only they can do, on their home host.
pub async fn update(
    state: &AppState,
    session: &Session,
    user_ref: UserRef,
    user_update: UserUpdate,
) -> ApiResult<UserProfile> {
    state
        .actors
        .update_home_user(user_ref, user_update, session.authorization())
        .await
}

/// Delete a user from their home server.
pub async fn delete_home_user(
    state: &AppState,
    session: &Session,
    user_ref: &UserRef,
) -> ApiResult<()> {
    if state.config.locality(&user_ref.host).is_remote() {
        return Err(ApiError::BadRequest(
            "Can only delete users from their home server".into(),
        ));
    }
    state
        .actors
        .delete_home_user(user_ref.clone(), session.authorization())
        .await
}

/// Whether a user is an admin of this host.
pub async fn is_host_admin(
    state: &AppState,
    user_ref: &UserRef,
) -> ApiResult<bool> {
    if state.config.locality(&user_ref.host).is_remote() {
        return Ok(false);
    }
    let user =
        queries::users::find_by_ref(&*state.db_pool, user_ref.clone()).await?;
    Ok(user.is_some_and(|user| user.is_admin()))
}

/// Auth requirements for user operations.
pub mod auth {
    use super::*;
    use crate::auth::Requirement as Req;

    pub fn create() -> Req {
        Req::HostAdmin.client_only()
    }

    pub fn get_all() -> Req {
        Req::HostAdmin.client_only()
    }

    pub fn update(user_ref: UserRef) -> Req {
        Req::User(user_ref).client_only()
    }

    pub fn delete(user_ref: UserRef) -> Req {
        Req::User(user_ref).or_admin().client_only()
    }
}
