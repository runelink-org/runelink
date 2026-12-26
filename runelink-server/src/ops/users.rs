use runelink_client::validation::validate_username;
use runelink_types::{
    user::{NewUser, User, UserRef, UserUpdate},
    ws::{FederationWsReply, FederationWsRequest},
};

use super::federation;
use crate::{
    auth::Session,
    error::{ApiError, ApiResult},
    queries,
    state::AppState,
};

/// Create a new user on this host, without a way to log in. Signup creates
/// users with passwords.
pub async fn create(
    state: &AppState,
    session: &Session,
    new_user: &NewUser,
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
        role: new_user.role,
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
    if state.config.locality(&user_ref.host).is_local() {
        let user =
            queries::users::get_by_ref(&*state.db_pool, user_ref).await?;
        Ok(user)
    } else {
        let host = user_ref.host.clone();
        let user = federation::request!(
            state,
            &host,
            None,
            FederationWsRequest::UsersGetByRef {
                user_ref: user_ref.clone()
            },
            FederationWsReply::UsersGetByRef(user) => user
        )?;
        if user.as_ref() != user_ref {
            return Err(ApiError::BadRequest(format!(
                "{host} returned another user than {user_ref}"
            )));
        }
        Ok(user)
    }
}

/// Change a user, which only they can do, on their home host.
pub async fn update(
    state: &AppState,
    session: &Session,
    user_ref: UserRef,
    user_update: UserUpdate,
) -> ApiResult<User> {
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

/// Delete the record of the remote user a peer acts for, which only their
/// home host can do (see `FederationAuth::new`).
pub async fn delete_remote_user_record(
    state: &AppState,
    session: &Session,
) -> ApiResult<()> {
    let user_ref = session.user_ref.as_ref().ok_or_else(|| {
        ApiError::AuthError("A delegated user is required".into())
    })?;
    if state.config.locality(&user_ref.host).is_local() {
        return Err(ApiError::BadRequest(
            "Cannot delete local users via federation".into(),
        ));
    }

    state
        .actors
        .delete_remote_user(user_ref.clone(), session.authorization())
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

    pub mod federated {
        use super::*;

        pub fn delete(user_ref: UserRef) -> Req {
            Req::FederatedUser(user_ref).federated_only()
        }
    }
}
