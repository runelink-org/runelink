use std::sync::Arc;

use runelink_client::validation::{validate_login_name, validate_username};
use runelink_types::auth::TokenResponse;
use runelink_types::login::{
    ApiTokenUpdate, CreatedApiToken, LinkedAccountLogin, Login, LoginId,
    LoginKind, LoginSession, LoginSessionId, NewApiToken, NewLinkedAccount,
    NewPassword,
};
use runelink_types::user::{NewUser, User, UserRef, UserRole};
use time::OffsetDateTime;

use crate::{
    actors::FirstLogin,
    auth::Session,
    auth_service,
    bearer_auth::Credential,
    db::{self, DbPool},
    error::{ApiError, ApiResult},
    ids::ConnId,
    queries,
    state::AppState,
    ws::ClientWsManager,
};

/// List the user's own logins.
pub async fn get_all(
    state: &AppState,
    session: &Session,
) -> ApiResult<Vec<Login>> {
    let auth = session.client_auth()?;
    queries::logins::get_by_user(&state.db_pool, &auth.user_ref).await
}

/// List the user's own sessions.
pub async fn get_sessions(
    state: &AppState,
    session: &Session,
) -> ApiResult<Vec<LoginSession>> {
    let auth = session.client_auth()?;
    let current = match auth.credential {
        Credential::Session(session_id) => Some(session_id),
        Credential::ApiToken(_) => None,
    };
    queries::logins::get_sessions_by_user(
        &state.db_pool,
        &auth.user_ref,
        current,
    )
    .await
}

pub async fn create_api_token(
    state: &AppState,
    session: &Session,
    new_token: NewApiToken,
) -> ApiResult<CreatedApiToken> {
    let auth = session.client_auth()?;
    let name = validate_login_name(&new_token.name)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    if new_token
        .expires_at
        .is_some_and(|expires_at| expires_at <= OffsetDateTime::now_utc())
    {
        return Err(ApiError::BadRequest(
            "The expiration must be in the future".into(),
        ));
    }
    let token = auth_service::generate_api_token();
    let login = queries::logins::insert_api_token(
        &state.db_pool,
        &auth.user_ref,
        &name,
        &auth_service::hash_api_token(&token),
        new_token.expires_at.map(db::storable_expiry).transpose()?,
    )
    .await?;
    Ok(CreatedApiToken { login, token })
}

pub async fn update_api_token(
    state: &AppState,
    session: &Session,
    login_id: LoginId,
    update: ApiTokenUpdate,
) -> ApiResult<Login> {
    let auth = session.client_auth()?;
    let name = validate_login_name(&update.name)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    queries::logins::update_api_token(
        &state.db_pool,
        &auth.user_ref,
        login_id,
        &name,
    )
    .await
}

/// Create a password for a user who has none, such as a linked account.
pub async fn create_password(
    state: &AppState,
    session: &Session,
    new_password: NewPassword,
) -> ApiResult<Login> {
    let auth = session.client_auth()?;
    let hash = auth_service::hash_password(new_password.password).await?;
    queries::logins::insert_password(&*state.db_pool, &auth.user_ref, &hash)
        .await
        .map_err(|error| match error {
            ApiError::UniqueViolation => {
                ApiError::Conflict("The user already has a password".into())
            }
            error => error,
        })
}

/// List the accounts that the user manages.
pub async fn get_linked_accounts(
    state: &AppState,
    session: &Session,
) -> ApiResult<Vec<User>> {
    let auth = session.client_auth()?;
    queries::logins::get_users_by_manager(&state.db_pool, &auth.user_ref).await
}

/// Create a user that the user manages. Only their manager can log in as them,
/// until they are given other logins.
pub async fn create_linked_account(
    state: &AppState,
    session: &Session,
    new_account: NewLinkedAccount,
) -> ApiResult<User> {
    let manager = &session.client_auth()?.user_ref;
    let name = validate_username(&new_account.name)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let new_user = NewUser {
        name,
        host: state.config.public_host().clone(),
        display_name: new_account.display_name,
        role: UserRole::User,
    };
    state
        .actors
        .create_user(
            new_user,
            Some(FirstLogin::Manager {
                name: manager.name.clone(),
            }),
            session.authorization(),
        )
        .await
}

/// Get one of the user's linked accounts, and the login that the user can log in
/// to it with.
pub async fn get_linked_account(
    state: &AppState,
    session: &Session,
    name: &str,
) -> ApiResult<(UserRef, LoginId)> {
    let manager = &session.client_auth()?.user_ref;
    let name = validate_username(name)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let user_ref = UserRef::new(name, manager.host.clone());
    let login_id = queries::logins::get_manager_login(
        &state.db_pool,
        &user_ref,
        &manager.name,
    )
    .await?;
    Ok((user_ref, login_id))
}

/// Start a session as one of the user's linked accounts.
pub async fn log_in_linked_account(
    state: &AppState,
    session: &Session,
    login: LinkedAccountLogin,
) -> ApiResult<TokenResponse> {
    let (user_ref, login_id) =
        get_linked_account(state, session, &login.name).await?;
    let issued = auth_service::start_session(
        state,
        user_ref,
        login_id,
        login.client_id,
        login.session_name,
        None,
    )
    .await?;
    Ok(issued.response)
}

/// Delete one of the user's API tokens or connected apps, or the password of a
/// linked account, closing its connections. The connection that asked, if any,
/// stays open and is only logged out, so that the client gets its reply.
pub async fn delete(
    state: &AppState,
    session: &Session,
    login_id: LoginId,
    asking: Option<ConnId>,
) -> ApiResult<()> {
    let user_ref = session.client_auth()?.user_ref.clone();
    revoke(
        &state.db_pool,
        &state.client_ws_manager,
        user_ref,
        Revoked::Login(login_id),
        asking,
    )
    .await
}

/// End one of the user's sessions, closing its connections as [`delete`] does.
pub async fn delete_session(
    state: &AppState,
    session: &Session,
    session_id: LoginSessionId,
    asking: Option<ConnId>,
) -> ApiResult<()> {
    let user_ref = session.client_auth()?.user_ref.clone();
    revoke(
        &state.db_pool,
        &state.client_ws_manager,
        user_ref,
        Revoked::Session(session_id),
        asking,
    )
    .await
}

enum Revoked {
    /// Along with the sessions it started
    Login(LoginId),
    Session(LoginSessionId),
}

/// Deletes one of the user's logins or sessions and closes its connections.
/// This runs in its own task, as a request is dropped when its client
/// disconnects, which could be after the deletion but before the connections
/// are closed.
async fn revoke(
    pool: &Arc<DbPool>,
    clients: &ClientWsManager,
    user_ref: UserRef,
    revoked: Revoked,
    asking: Option<ConnId>,
) -> ApiResult<()> {
    let (pool, clients) = (pool.clone(), clients.clone());
    tokio::spawn(async move {
        let credential = match revoked {
            Revoked::Login(id) => {
                match queries::logins::delete(&pool, &user_ref, id).await? {
                    Some(LoginKind::ApiToken) => Credential::ApiToken(id),
                    // Its sessions, however many, were deleted with it.
                    Some(_) => {
                        return auth_service::close_inactive(
                            &pool, &clients, asking,
                        )
                        .await;
                    }
                    None => return Err(ApiError::NotFound),
                }
            }
            Revoked::Session(id) => {
                if !queries::logins::delete_session(&pool, &user_ref, id)
                    .await?
                {
                    return Err(ApiError::NotFound);
                }
                Credential::Session(id)
            }
        };
        clients.revoke(&user_ref, credential, asking).await;
        Ok(())
    })
    .await?
}

/// Auth requirements for login operations.
pub mod auth {
    use crate::auth::Requirement as Req;

    pub fn manage() -> Req {
        Req::Client
    }
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeMap, time::Duration};

    use runelink_types::Host;
    use tokio::{sync::mpsc, time::timeout};

    use super::*;
    use crate::{bearer_auth::ClientAuth, presence::Presence};

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn revoking_closes_connections_even_if_the_request_is_dropped() {
        let url = std::env::var("DATABASE_URL")
            .expect("Set DATABASE_URL to a migrated test database");
        let pool = Arc::new(DbPool::connect(&url).await.unwrap());
        let user_ref = UserRef::new(
            format!("revoke-test-{}", LoginId::new().as_uuid().simple()),
            Host::parse("localhost").unwrap(),
        );
        sqlx::query(
            "INSERT INTO users (name, host, role) VALUES ($1, $2, 'user')",
        )
        .bind(&user_ref.name)
        .bind(&user_ref.host)
        .execute(&*pool)
        .await
        .unwrap();
        let token = queries::logins::insert_api_token(
            &pool,
            &user_ref,
            "bot",
            user_ref.name.as_bytes(),
            None,
        )
        .await
        .unwrap();
        let clients = ClientWsManager::new(Presence::new().0);
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let conn_id =
            clients.register_connection(sender, BTreeMap::new()).await;
        let auth = ClientAuth {
            user_ref: user_ref.clone(),
            credential: Credential::ApiToken(token.id),
        };
        clients.authenticate_connection(conn_id, auth).await;

        // The deletion waits for this lock, so the request is dropped first.
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM logins WHERE id = $1 FOR UPDATE")
            .bind(token.id.as_uuid())
            .execute(&mut *tx)
            .await
            .unwrap();
        let request = revoke(
            &pool,
            &clients,
            user_ref.clone(),
            Revoked::Login(token.id),
            None,
        );
        let dropped = timeout(Duration::from_millis(200), request).await;
        assert!(dropped.is_err());
        tx.rollback().await.unwrap();

        let closed = timeout(Duration::from_secs(5), receiver.recv()).await;
        assert_eq!(closed.expect("the connection should close"), None);

        sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&user_ref.name)
            .execute(&*pool)
            .await
            .unwrap();
    }
}
