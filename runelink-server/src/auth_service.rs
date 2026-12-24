use argon2::{
    Argon2, PasswordHasher, PasswordVerifier, password_hash::phc::PasswordHash,
};
use jsonwebtoken::{Algorithm, Header, Validation};
use runelink_client::validation::validate_username;
use runelink_types::{
    ClientAccessClaims, NewUser, RefreshToken, SignupRequest, TokenResponse,
    User, UserRef, UserRole,
    auth::{AuthTokenPasswordRequest, AuthTokenRefreshRequest},
};
use time::{Duration, OffsetDateTime};
use tokio::sync::Semaphore;

use crate::{
    auth::Authorization,
    bearer_auth::ClientAuth,
    error::{ApiError, ApiResult},
    ids::ConnId,
    queries,
    state::AppState,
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

/// How long a deleted user's name stays reserved: longer than any token
/// issued to the deleted user stays valid, plus validator leeway and skew.
pub const NAME_REUSE_DELAY: Duration =
    Duration::minutes(ACCESS_TOKEN_LIFETIME.whole_minutes() + 5);

pub struct IssuedClientToken {
    pub user_ref: UserRef,
    pub response: TokenResponse,
}

pub fn authenticate_access_token(
    state: &AppState,
    access_token: &str,
) -> ApiResult<ClientAuth> {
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

    Ok(ClientAuth {
        claims: data.claims,
    })
}

/// Authenticate a client websocket connection as a user that still exists.
///
/// Unlike single requests, a connection can outlive many requests, so it is
/// checked against the database once. The check runs after registering the
/// connection: a concurrent deletion either deauthenticates it afterwards or
/// is seen by the check.
pub async fn authenticate_connection(
    state: &AppState,
    conn_id: ConnId,
    user_ref: UserRef,
) -> ApiResult<()> {
    let authenticated = state
        .client_ws_manager
        .authenticate_connection(conn_id, user_ref.clone())
        .await;
    if !authenticated {
        return Err(ApiError::Internal(
            "Client websocket connection not registered".into(),
        ));
    }
    if let Err(error) =
        queries::users::get_by_ref(&*state.db_pool, user_ref).await
    {
        state
            .client_ws_manager
            .deauthenticate_connection(conn_id)
            .await;
        return Err(match error {
            ApiError::NotFound => {
                ApiError::AuthError("User no longer exists".into())
            }
            error => error,
        });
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

pub async fn signup(
    state: &AppState,
    request: SignupRequest,
) -> ApiResult<User> {
    let name = validate_username(&request.name)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let new_user = NewUser {
        name,
        host: state.config.public_host().clone(),
        role: UserRole::User,
    };
    let password = request.password;
    let password_hash = run_password_work(move || {
        Argon2::default()
            .hash_password(password.as_bytes())
            .map(|hash| hash.to_string())
    })
    .await?
    .map_err(|error| ApiError::Internal(format!("hashing error: {error}")))?;
    // The user and their account are created together.
    state
        .actors
        .create_user(new_user, Some(password_hash), Authorization::host())
        .await
}

pub async fn issue_password_token(
    state: &AppState,
    request: AuthTokenPasswordRequest,
) -> ApiResult<IssuedClientToken> {
    let username = validate_username(&request.username)
        .map_err(|error| ApiError::BadRequest(error.to_string()))?;
    let client_id = request.client_id.unwrap_or_else(|| "default".into());
    let scope = request.scope.unwrap_or_else(|| "openid".into());

    let user = queries::users::get_by_ref(
        &*state.db_pool,
        UserRef::new(username, state.config.public_host().clone()),
    )
    .await?;

    let user_ref = user.as_ref();
    let account =
        queries::accounts::get_by_user(&state.db_pool, user_ref.clone())
            .await?;
    run_password_work(move || {
        let parsed_hash = PasswordHash::new(&account.password_hash)
            .map_err(|_| ApiError::AuthError("invalid password hash".into()))?;
        Argon2::default()
            .verify_password(request.password.as_bytes(), &parsed_hash)
            .map_err(|_| ApiError::AuthError("invalid credentials".into()))
    })
    .await??;

    issue_client_token_response(state, user_ref, client_id, scope).await
}

pub async fn issue_refresh_token(
    state: &AppState,
    request: AuthTokenRefreshRequest,
) -> ApiResult<IssuedClientToken> {
    let refresh_token =
        queries::tokens::get_refresh(&state.db_pool, &request.refresh_token)
            .await?;

    let now = OffsetDateTime::now_utc();
    if refresh_token.revoked || refresh_token.expires_at <= now {
        return Err(ApiError::AuthError(
            "refresh token expired or revoked".into(),
        ));
    }

    let user_ref = UserRef::new(
        refresh_token.user_name.clone(),
        refresh_token.user_host.clone(),
    );
    let client_id =
        request.client_id.unwrap_or(refresh_token.client_id.clone());
    let scope = request.scope.unwrap_or_else(|| "openid".into());

    let issued =
        issue_client_token_response(state, user_ref, client_id, scope).await?;
    queries::tokens::expire_refresh_by(
        &state.db_pool,
        &refresh_token.token,
        now + REFRESH_TOKEN_REUSE_GRACE,
    )
    .await?;
    Ok(issued)
}

async fn issue_client_token_response(
    state: &AppState,
    user_ref: UserRef,
    client_id: String,
    scope: String,
) -> ApiResult<IssuedClientToken> {
    let lifetime = ACCESS_TOKEN_LIFETIME;
    let claims = ClientAccessClaims::new(
        &user_ref,
        client_id.clone(),
        state.config.api_url(),
        scope,
        lifetime,
    );
    let access_token = jsonwebtoken::encode(
        &Header::new(Algorithm::EdDSA),
        &claims,
        &state.key_manager.private_key,
    )
    .map_err(|error| ApiError::Internal(format!("jwt error: {error}")))?;

    let refresh_token =
        RefreshToken::new(user_ref.clone(), client_id, REFRESH_TOKEN_LIFETIME);
    // Issuing is when a user's tokens grow, so their stale ones go then.
    queries::tokens::delete_stale_refresh(
        &state.db_pool,
        &user_ref,
        refresh_token.issued_at,
    )
    .await?;
    queries::tokens::insert_refresh(&state.db_pool, &refresh_token).await?;

    Ok(IssuedClientToken {
        user_ref,
        response: TokenResponse {
            access_token,
            token_type: "Bearer".into(),
            expires_in: lifetime.whole_seconds(),
            refresh_token: refresh_token.token,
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
