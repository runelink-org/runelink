use std::sync::Arc;

use runelink_client::validation::validate_login_name;
use runelink_types::login::{
    CreatedApiToken, Login, LoginId, LoginSession, LoginSessionId, NewApiToken,
};
use runelink_types::user::UserRef;
use time::OffsetDateTime;

use crate::{
    auth::Session,
    auth_service,
    bearer_auth::Credential,
    db::DbPool,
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
        new_token.expires_at,
    )
    .await?;
    Ok(CreatedApiToken { login, token })
}

/// Revoke one of the user's API tokens, closing its connections. The connection
/// that asked, if any, stays open and is only logged out, so that the client
/// gets its reply. Passwords can't be deleted, as there is no way to add one
/// again yet.
pub async fn delete(
    state: &AppState,
    session: &Session,
    login_id: LoginId,
    asking: Option<ConnId>,
) -> ApiResult<()> {
    let user_ref = session.client_auth()?.user_ref.clone();
    let credential = Credential::ApiToken(login_id);
    revoke(
        &state.db_pool,
        &state.client_ws_manager,
        user_ref,
        credential,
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
    let credential = Credential::Session(session_id);
    revoke(
        &state.db_pool,
        &state.client_ws_manager,
        user_ref,
        credential,
        asking,
    )
    .await
}

/// Deletes one of the user's credentials and closes its connections. This runs
/// in its own task, as a request is dropped when its client disconnects, which
/// could be after the deletion but before the connections are closed.
async fn revoke(
    pool: &Arc<DbPool>,
    clients: &ClientWsManager,
    user_ref: UserRef,
    credential: Credential,
    asking: Option<ConnId>,
) -> ApiResult<()> {
    let (pool, clients) = (pool.clone(), clients.clone());
    tokio::spawn(async move {
        let deleted = match credential {
            Credential::ApiToken(id) => {
                queries::logins::delete_api_token(&pool, &user_ref, id).await?
            }
            Credential::Session(id) => {
                queries::logins::delete_session(&pool, &user_ref, id).await?
            }
        };
        if !deleted {
            return Err(ApiError::NotFound);
        }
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
        let credential = Credential::ApiToken(token.id);

        let clients = ClientWsManager::new(Presence::new().0);
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let conn_id =
            clients.register_connection(sender, BTreeMap::new()).await;
        let auth = ClientAuth {
            user_ref: user_ref.clone(),
            credential,
        };
        clients.authenticate_connection(conn_id, auth).await;

        // The deletion waits for this lock, so the request is dropped first.
        let mut tx = pool.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM logins WHERE id = $1 FOR UPDATE")
            .bind(token.id.as_uuid())
            .execute(&mut *tx)
            .await
            .unwrap();
        let request =
            revoke(&pool, &clients, user_ref.clone(), credential, None);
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
