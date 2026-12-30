use argon2::{
    Argon2, PasswordHasher, PasswordVerifier, password_hash::phc::PasswordHash,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, Header, Validation};
use rand::{TryRng, rngs::SysRng};
use runelink_client::validation::{validate_login_name, validate_username};
use runelink_types::{
    API_TOKEN_PREFIX, ClientAccessClaims, LoginId, LoginSessionId, NewUser,
    SignupRequest, TokenResponse, User, UserRef, UserRole,
    auth::{AuthTokenPasswordRequest, AuthTokenRefreshRequest},
};
use sha2::{Digest, Sha256};
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
use tokio::sync::Semaphore;

use crate::{
    actors::FirstLogin,
    auth::{Authorization, check_allowed},
    bearer_auth::{ClientAuth, Credential},
    db::DbPool,
    error::{ApiError, ApiResult},
    ids::ConnId,
    oauth::Approval,
    queries,
    state::AppState,
    ws::ClientWsManager,
};

/// How long issued client access tokens are valid.
const ACCESS_TOKEN_LIFETIME: Duration = Duration::hours(1);

/// How long issued refresh tokens are valid. Each refresh replaces the token,
/// so a session ends after this long without one.
const REFRESH_TOKEN_LIFETIME: Duration = Duration::days(30);

/// How long a refresh token still works after it is used. Clients that share
/// stored credentials, like browser tabs or overlapping CLI commands, can
/// refresh with the same token at about the same time, and each gets its own
/// replacement instead of all but one being logged out.
const REFRESH_TOKEN_REUSE_GRACE: Duration = Duration::minutes(2);

/// How long a deleted user's name stays reserved, so that nothing still in
/// flight for the deleted user can reach a new one. Their tokens stop working
/// at once.
pub const NAME_REUSE_DELAY: Duration = Duration::hours(1);

/// How often expired logins and sessions are deleted.
const EXPIRY_INTERVAL: std::time::Duration = std::time::Duration::from_secs(60);

pub struct IssuedClientToken {
    pub auth: ClientAuth,
    pub response: TokenResponse,
}

pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    SysRng
        .try_fill_bytes(&mut bytes)
        .expect("failed to obtain token entropy from the OS");
    URL_SAFE_NO_PAD.encode(bytes)
}

pub fn generate_api_token() -> String {
    format!("{API_TOKEN_PREFIX}{}", generate_token())
}

pub fn hash_api_token(token: &str) -> [u8; 32] {
    Sha256::digest(token.as_bytes()).into()
}

/// Authenticate an access token or an API token, whose session or login must
/// not have been revoked.
pub async fn authenticate_access_token(
    state: &AppState,
    access_token: &str,
) -> ApiResult<ClientAuth> {
    let auth = if access_token.starts_with(API_TOKEN_PREFIX) {
        let token_hash = hash_api_token(access_token);
        queries::logins::use_api_token(&state.db_pool, &token_hash).await?
    } else {
        let session_id = decode_access_token(state, access_token)?.session_id;
        queries::logins::find_session(&state.db_pool, session_id).await?
    };
    auth.ok_or_else(|| ApiError::AuthError("Expired or revoked token".into()))
}

fn decode_access_token(
    state: &AppState,
    access_token: &str,
) -> ApiResult<ClientAccessClaims> {
    let server_id = state.config.api_url();
    let mut validation = Validation::new(Algorithm::EdDSA);
    validation.set_audience(std::slice::from_ref(&server_id));
    validation.set_issuer(std::slice::from_ref(&server_id));

    let data = jsonwebtoken::decode::<ClientAccessClaims>(
        access_token,
        &state.key_manager.decoding_key,
        &validation,
    )
    .map_err(|_| ApiError::AuthError("Invalid or expired token".into()))?;
    Ok(data.claims)
}

/// Authenticate a client websocket connection as a user that is still logged
/// in.
///
/// Requests on a connection aren't checked against the database again, so
/// revoking or expiring its credential closes it. The check here runs
/// after registering the connection: a concurrent revocation or user deletion
/// either ends it afterwards or is seen by the check.
pub async fn authenticate_connection(
    state: &AppState,
    conn_id: ConnId,
    auth: ClientAuth,
) -> ApiResult<()> {
    check_allowed(&state.config, &auth.user_ref)?;
    let authenticated = state
        .client_ws_manager
        .authenticate_connection(conn_id, auth.clone())
        .await;
    if !authenticated {
        return Err(ApiError::Internal(
            "Client websocket connection not registered".into(),
        ));
    }
    // Logins are deleted with their user.
    let result = match queries::logins::find_inactive(
        &state.db_pool,
        std::slice::from_ref(&auth),
    )
    .await
    {
        Ok(inactive) if inactive.is_empty() => return Ok(()),
        Ok(_) => ApiError::AuthError("No longer logged in".into()),
        Err(error) => error,
    };
    state
        .client_ws_manager
        .deauthenticate_connection(conn_id)
        .await;
    Err(result)
}

/// Deletes logins and sessions soon after they expire and closes their
/// connections, for as long as the host runs.
pub async fn run_expiry(state: AppState) {
    loop {
        tokio::time::sleep(EXPIRY_INTERVAL).await;
        if let Err(error) = delete_expired(&state).await {
            log::warn!("Failed to delete expired logins: {error}");
        }
    }
}

async fn delete_expired(state: &AppState) -> ApiResult<()> {
    queries::logins::delete_expired(&state.db_pool).await?;
    close_inactive(&state.db_pool, &state.client_ws_manager, None).await
}

/// Closes the connections of those whose API token or session was deleted. The
/// connection that asked, if any, is only logged out.
pub async fn close_inactive(
    pool: &DbPool,
    clients: &ClientWsManager,
    asking: Option<ConnId>,
) -> ApiResult<()> {
    let auths = clients.all_authenticated().await;
    for auth in queries::logins::find_inactive(pool, &auths).await? {
        clients
            .revoke(&auth.user_ref, auth.credential, asking)
            .await;
    }
    Ok(())
}

/// Hashes or checks a password off the async workers, a few at a time, since
/// each is slow and takes 19 MiB on purpose.
async fn run_password_work<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> ApiResult<T> {
    static PERMITS: Semaphore = Semaphore::const_new(4);
    let permit = PERMITS
        .acquire()
        .await
        .expect("the semaphore is never closed");
    Ok(tokio::task::spawn_blocking(move || {
        let _permit = permit;
        work()
    })
    .await?)
}

pub async fn hash_password(password: String) -> ApiResult<String> {
    if password.is_empty() {
        return Err(ApiError::BadRequest("The password is empty".into()));
    }
    run_password_work(move || {
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
    })
    .await?
    .map_err(|error| ApiError::Internal(format!("hashing error: {error}")))
}

pub async fn signup(
    state: &AppState,
    request: SignupRequest,
) -> ApiResult<User> {
    let name = validate_username(&request.name)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let new_user = NewUser {
        name,
        host: state.config.public_host().clone(),
        display_name: None,
        role: UserRole::User,
    };
    let user_ref = UserRef::new(new_user.name.clone(), new_user.host.clone());
    check_allowed(&state.config, &user_ref)?;
    let hash = hash_password(request.password).await?;
    // The user and their password are created together.
    state
        .actors
        .create_user(
            new_user,
            Some(FirstLogin::Password { hash }),
            Authorization::host(),
        )
        .await
}

pub async fn issue_password_token(
    state: &AppState,
    request: AuthTokenPasswordRequest,
) -> ApiResult<IssuedClientToken> {
    let username = validate_username(&request.username)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let user_ref = UserRef::new(username, state.config.public_host().clone());
    let login =
        queries::logins::get_password(&state.db_pool, &user_ref).await?;
    run_password_work(move || {
        let parsed_hash = PasswordHash::new(&login.password_hash)
            .map_err(|_| ApiError::AuthError("invalid password hash".into()))?;
        Argon2::default()
            .verify_password(request.password.as_bytes(), &parsed_hash)
            .map_err(|_| ApiError::AuthError("invalid credentials".into()))
    })
    .await??;
    start_session(
        state,
        user_ref,
        login.id,
        request.client_id,
        request.session_name,
        request.scope,
    )
    .await
}

/// Start a session for a client that logged in.
pub async fn start_session(
    state: &AppState,
    user_ref: UserRef,
    login_id: LoginId,
    client_id: Option<String>,
    session_name: Option<String>,
    scope: Option<String>,
) -> ApiResult<IssuedClientToken> {
    let client_id = client_id.unwrap_or_else(|| "default".into());
    let scope = scope.unwrap_or_else(|| "openid".into());
    let session_name = session_name
        .map(|name| validate_login_name(&name))
        .transpose()
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let now = OffsetDateTime::now_utc();
    let mut tx = state.db_pool.begin().await?;
    queries::logins::touch(&mut *tx, login_id).await?;
    let session_id = queries::logins::insert_session(
        &mut *tx,
        login_id,
        &client_id,
        session_name.as_deref(),
        now,
        now + REFRESH_TOKEN_LIFETIME,
    )
    .await?;
    let issued =
        issue_client_tokens(state, &mut tx, user_ref, session_id, scope, now)
            .await?;
    tx.commit().await?;
    Ok(issued)
}

/// Start a session for an app that exchanged its code, connecting the app if it
/// wasn't already.
pub async fn issue_app_token(
    state: &AppState,
    approval: Approval,
) -> ApiResult<IssuedClientToken> {
    let approved_by = [approval.approved_by];
    let inactive =
        queries::logins::find_inactive(&state.db_pool, &approved_by).await?;
    if !inactive.is_empty() {
        return Err(ApiError::AuthError("The approval was revoked".into()));
    }
    let login_id = queries::logins::upsert_app(
        &state.db_pool,
        &approval.user_ref,
        &approval.request.client_id,
        &approval.app_name,
    )
    .await?;
    start_session(
        state,
        approval.user_ref,
        login_id,
        Some(approval.request.client_id),
        Some(approval.app_name),
        None,
    )
    .await
}

pub async fn issue_refresh_token(
    state: &AppState,
    request: AuthTokenRefreshRequest,
) -> ApiResult<IssuedClientToken> {
    let scope = request.scope.unwrap_or_else(|| "openid".into());
    let now = OffsetDateTime::now_utc();
    let mut tx = state.db_pool.begin().await?;
    // The client ID is only checked for apps, as the web client may send another
    // one than it logged in with.
    let (session_id, login_id, user_ref) = queries::logins::extend_session(
        &mut *tx,
        &request.refresh_token,
        request.client_id.as_deref(),
        now,
        now + REFRESH_TOKEN_LIFETIME,
    )
    .await?
    .ok_or_else(|| {
        ApiError::AuthError("Expired or revoked refresh token".into())
    })?;
    queries::logins::expire_refresh_token_by(
        &mut *tx,
        &request.refresh_token,
        now + REFRESH_TOKEN_REUSE_GRACE,
    )
    .await?;
    let issued =
        issue_client_tokens(state, &mut tx, user_ref, session_id, scope, now)
            .await?;
    tx.commit().await?;
    // Deleting a login locks it before its sessions, so this would deadlock with
    // that while the session is locked. The client needs its new tokens anyway.
    if let Err(error) =
        queries::logins::touch(state.db_pool.as_ref(), login_id).await
    {
        log::warn!("Failed noting that login {login_id} was used: {error}");
    }
    Ok(issued)
}

async fn issue_client_tokens(
    state: &AppState,
    connection: &mut PgConnection,
    user_ref: UserRef,
    session_id: LoginSessionId,
    scope: String,
    now: OffsetDateTime,
) -> ApiResult<IssuedClientToken> {
    check_allowed(&state.config, &user_ref)?;
    let claims = ClientAccessClaims::new(
        &user_ref,
        session_id,
        state.config.api_url(),
        scope,
        ACCESS_TOKEN_LIFETIME,
    );
    let access_token = jsonwebtoken::encode(
        &Header::new(Algorithm::EdDSA),
        &claims,
        &state.key_manager.private_key,
    )
    .map_err(|error| ApiError::Internal(format!("jwt error: {error}")))?;
    let refresh_token = generate_token();
    queries::logins::insert_refresh_token(
        connection,
        &refresh_token,
        session_id,
        now,
        now + REFRESH_TOKEN_LIFETIME,
    )
    .await?;

    Ok(IssuedClientToken {
        auth: ClientAuth {
            user_ref,
            credential: Credential::Session(session_id),
        },
        response: TokenResponse {
            access_token,
            token_type: "Bearer".into(),
            expires_in: ACCESS_TOKEN_LIFETIME.whole_seconds(),
            refresh_token,
            scope: claims.scope,
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verifies_existing_argon2_password_hashes() {
        // Argon2 0.5.3 PHC test vector for the password "password".
        let hash = PasswordHash::new("$argon2id$v=19$m=65536,t=2,p=1$c29tZXNhbHQ$CTFhFdXPJO1aFaMaO6Mm5c8y7cJHAph8ArZWb2GRPPc").unwrap();
        assert!(
            Argon2::default()
                .verify_password(b"password", &hash)
                .is_ok()
        );
        assert!(
            Argon2::default()
                .verify_password(b"wrong password", &hash)
                .is_err()
        );
    }

    #[test]
    fn new_password_hashes_use_random_salts_and_verify() {
        let first = Argon2::default()
            .hash_password(b"password")
            .unwrap()
            .to_string();
        let second = Argon2::default()
            .hash_password(b"password")
            .unwrap()
            .to_string();
        assert_ne!(first, second);
        let hash = PasswordHash::new(&first).unwrap();
        assert!(
            Argon2::default()
                .verify_password(b"password", &hash)
                .is_ok()
        );
        assert!(
            Argon2::default()
                .verify_password(b"wrong password", &hash)
                .is_err()
        );
    }
}
