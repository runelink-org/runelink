use runelink_types::{
    Host, Login, LoginId, LoginKind, LoginSession, LoginSessionId, User,
    UserRef, UserRole,
};
use std::collections::HashSet;

use sqlx::PgExecutor;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::{
    bearer_auth::{ClientAuth, Credential},
    db::DbPool,
    error::ApiResult,
};

pub async fn insert_password(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
    password_hash: &str,
) -> ApiResult<Login> {
    let login = sqlx::query_as!(
        Login,
        r#"
        INSERT INTO logins (id, user_name, user_host, kind, password_hash)
        VALUES ($1, $2, $3, 'password', $4)
        RETURNING id AS "id: LoginId", kind AS "kind: LoginKind", name,
            manager_name, client_id, created_at, last_used_at, expires_at
        "#,
        LoginId::new() as LoginId,
        user_ref.name,
        user_ref.host.as_str(),
        password_hash,
    )
    .fetch_one(executor)
    .await?;
    Ok(login)
}

/// Let another user of the same host log in as a user.
pub async fn insert_manager(
    executor: impl PgExecutor<'_>,
    user_ref: &UserRef,
    manager_name: &str,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        INSERT INTO logins (id, user_name, user_host, kind, manager_name)
        VALUES ($1, $2, $3, 'manager', $4)
        "#,
        LoginId::new() as LoginId,
        user_ref.name,
        user_ref.host.as_str(),
        manager_name,
    )
    .execute(executor)
    .await?;
    Ok(())
}

pub async fn insert_api_token(
    pool: &DbPool,
    user_ref: &UserRef,
    name: &str,
    token_hash: &[u8],
    expires_at: Option<OffsetDateTime>,
) -> ApiResult<Login> {
    let login = sqlx::query_as!(
        Login,
        r#"
        INSERT INTO logins (
            id, user_name, user_host, kind, name, token_hash, expires_at
        )
        VALUES ($1, $2, $3, 'api_token', $4, $5, $6)
        RETURNING id AS "id: LoginId", kind AS "kind: LoginKind", name,
            manager_name, client_id, created_at, last_used_at, expires_at
        "#,
        LoginId::new() as LoginId,
        user_ref.name,
        user_ref.host.as_str(),
        name,
        token_hash,
        expires_at,
    )
    .fetch_one(pool)
    .await?;
    Ok(login)
}

/// Rename one of a user's API tokens.
pub async fn update_api_token(
    pool: &DbPool,
    user_ref: &UserRef,
    login_id: LoginId,
    name: &str,
) -> ApiResult<Login> {
    let login = sqlx::query_as!(
        Login,
        r#"
        UPDATE logins SET name = $4
        WHERE id = $1 AND user_name = $2 AND user_host = $3
            AND kind = 'api_token'
        RETURNING id AS "id: LoginId", kind AS "kind: LoginKind", name,
            manager_name, client_id, created_at, last_used_at, expires_at
        "#,
        login_id as LoginId,
        user_ref.name,
        user_ref.host.as_str(),
        name,
    )
    .fetch_one(pool)
    .await?;
    Ok(login)
}

/// Connect an app to a user, or update the name of one that already is.
pub async fn upsert_app(
    pool: &DbPool,
    user_ref: &UserRef,
    client_id: &str,
    name: &str,
) -> ApiResult<LoginId> {
    let login_id = sqlx::query_scalar!(
        r#"
        INSERT INTO logins (
            id, user_name, user_host, kind, name, client_id, last_used_at
        )
        VALUES ($1, $2, $3, 'app', $4, $5, NOW())
        ON CONFLICT (user_name, user_host, client_id) WHERE kind = 'app'
        DO UPDATE SET name = EXCLUDED.name, last_used_at = NOW()
        RETURNING id AS "id: LoginId"
        "#,
        LoginId::new() as LoginId,
        user_ref.name,
        user_ref.host.as_str(),
        name,
        client_id,
    )
    .fetch_one(pool)
    .await?;
    Ok(login_id)
}

pub struct PasswordLogin {
    pub id: LoginId,
    pub password_hash: String,
}

pub async fn get_password(
    pool: &DbPool,
    user_ref: &UserRef,
) -> ApiResult<PasswordLogin> {
    let login = sqlx::query_as!(
        PasswordLogin,
        r#"
        SELECT id AS "id: LoginId", password_hash AS "password_hash!"
        FROM logins
        WHERE user_name = $1 AND user_host = $2 AND kind = 'password'
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_one(pool)
    .await?;
    Ok(login)
}

/// Get the login that lets another user of the same host log in as a user.
pub async fn get_manager_login(
    pool: &DbPool,
    user_ref: &UserRef,
    manager_name: &str,
) -> ApiResult<LoginId> {
    let login_id = sqlx::query_scalar!(
        r#"
        SELECT id AS "id: LoginId"
        FROM logins
        WHERE user_name = $1 AND user_host = $2 AND manager_name = $3
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        manager_name,
    )
    .fetch_one(pool)
    .await?;
    Ok(login_id)
}

/// Get the users that `manager` can log in as, oldest first.
pub async fn get_users_by_manager(
    pool: &DbPool,
    manager: &UserRef,
) -> ApiResult<Vec<User>> {
    let users = sqlx::query_as!(
        User,
        r#"
        SELECT u.name, u.host AS "host: Host", u.display_name,
            u.role AS "role: UserRole", u.created_at, u.updated_at, u.synced_at
        FROM users u
        JOIN logins l ON l.user_name = u.name AND l.user_host = u.host
        WHERE l.manager_name = $1 AND l.user_host = $2
        ORDER BY l.created_at, l.id
        "#,
        manager.name,
        manager.host.as_str(),
    )
    .fetch_all(pool)
    .await?;
    Ok(users)
}

/// Get a user's logins that haven't expired, oldest first.
pub async fn get_by_user(
    pool: &DbPool,
    user_ref: &UserRef,
) -> ApiResult<Vec<Login>> {
    let logins = sqlx::query_as!(
        Login,
        r#"
        SELECT id AS "id: LoginId", kind AS "kind: LoginKind", name,
            manager_name, client_id, created_at, last_used_at, expires_at
        FROM logins
        WHERE user_name = $1 AND user_host = $2
            AND (expires_at IS NULL OR expires_at > NOW())
        ORDER BY created_at, id
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_all(pool)
    .await?;
    Ok(logins)
}

/// Get a user's sessions that haven't expired, most recently used first.
pub async fn get_sessions_by_user(
    pool: &DbPool,
    user_ref: &UserRef,
    current: Option<LoginSessionId>,
) -> ApiResult<Vec<LoginSession>> {
    let sessions = sqlx::query_as!(
        LoginSession,
        r#"
        SELECT s.id AS "id: LoginSessionId", l.kind AS "login_kind: LoginKind",
            s.name, s.created_at, s.last_used_at, s.expires_at,
            s.id IS NOT DISTINCT FROM $3 AS "current!"
        FROM sessions s
        JOIN logins l ON l.id = s.login_id
        WHERE l.user_name = $1 AND l.user_host = $2 AND s.expires_at > NOW()
        ORDER BY s.last_used_at DESC, s.id
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        current as Option<LoginSessionId>,
    )
    .fetch_all(pool)
    .await?;
    Ok(sessions)
}

/// Find the API token with a hash, and note that it was used.
pub async fn use_api_token(
    pool: &DbPool,
    token_hash: &[u8],
) -> ApiResult<Option<ClientAuth>> {
    let Some(login) = sqlx::query!(
        r#"
        SELECT id AS "id: LoginId", user_name, user_host AS "user_host: Host",
            last_used_at IS NULL OR last_used_at < NOW() - INTERVAL '1 minute'
                AS "is_stale!"
        FROM logins
        WHERE token_hash = $1 AND (expires_at IS NULL OR expires_at > NOW())
        "#,
        token_hash,
    )
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    // Not on every request, to save writes
    if login.is_stale {
        touch(pool, login.id).await?;
    }
    Ok(Some(ClientAuth {
        user_ref: UserRef::new(login.user_name, login.user_host),
        credential: Credential::ApiToken(login.id),
    }))
}

/// Note that a login was used.
pub async fn touch(
    executor: impl PgExecutor<'_>,
    login_id: LoginId,
) -> ApiResult<()> {
    sqlx::query!(
        "UPDATE logins SET last_used_at = NOW() WHERE id = $1",
        login_id as LoginId,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Find who a session that hasn't expired belongs to.
pub async fn find_session(
    pool: &DbPool,
    session_id: LoginSessionId,
) -> ApiResult<Option<ClientAuth>> {
    let session = sqlx::query!(
        r#"
        SELECT l.user_name, l.user_host AS "user_host: Host"
        FROM sessions s
        JOIN logins l ON l.id = s.login_id
        WHERE s.id = $1 AND s.expires_at > NOW()
        "#,
        session_id as LoginSessionId,
    )
    .fetch_optional(pool)
    .await?;
    Ok(session.map(|session| ClientAuth {
        user_ref: UserRef::new(session.user_name, session.user_host),
        credential: Credential::Session(session_id),
    }))
}

/// Find those whose API token or session was deleted.
pub async fn find_inactive<'a>(
    pool: &DbPool,
    auths: &'a [ClientAuth],
) -> ApiResult<Vec<&'a ClientAuth>> {
    let credential_id = |auth: &ClientAuth| match auth.credential {
        Credential::ApiToken(login_id) => login_id.as_uuid(),
        Credential::Session(session_id) => session_id.as_uuid(),
    };
    let ids: Vec<_> = auths.iter().map(credential_id).collect();
    let inactive = sqlx::query_scalar!(
        r#"
        SELECT id AS "id!"
        FROM UNNEST($1::UUID[]) AS ids (id)
        WHERE id NOT IN (SELECT id FROM logins WHERE id = ANY($1))
            AND id NOT IN (SELECT id FROM sessions WHERE id = ANY($1))
        "#,
        &ids,
    )
    .fetch_all(pool)
    .await?;
    let inactive = HashSet::<Uuid>::from_iter(inactive);
    Ok(auths
        .iter()
        .filter(|auth| inactive.contains(&credential_id(auth)))
        .collect())
}

pub async fn insert_session(
    executor: impl PgExecutor<'_>,
    login_id: LoginId,
    client_id: &str,
    name: Option<&str>,
    now: OffsetDateTime,
    expires_at: OffsetDateTime,
) -> ApiResult<LoginSessionId> {
    let session_id = LoginSessionId::new();
    sqlx::query!(
        r#"
        INSERT INTO sessions (
            id, login_id, client_id, name, created_at, last_used_at, expires_at
        )
        VALUES ($1, $2, $3, $4, $5, $5, $6)
        "#,
        session_id as LoginSessionId,
        login_id as LoginId,
        client_id,
        name,
        now,
        expires_at,
    )
    .execute(executor)
    .await?;
    Ok(session_id)
}

/// Note that the session of a refresh token was used and extend it, returning
/// its login and user. Returns None if the token expired, its session was
/// revoked, or it belongs to another app.
pub async fn extend_session(
    executor: impl PgExecutor<'_>,
    refresh_token: &str,
    client_id: Option<&str>,
    now: OffsetDateTime,
    expires_at: OffsetDateTime,
) -> ApiResult<Option<(LoginSessionId, LoginId, UserRef)>> {
    let session = sqlx::query!(
        r#"
        UPDATE sessions s
        SET last_used_at = $2, expires_at = $3
        FROM refresh_tokens t, logins l
        WHERE t.token = $1 AND t.expires_at > $2
            AND s.id = t.session_id AND s.expires_at > $2
            AND l.id = s.login_id
            AND (l.client_id IS NULL OR l.client_id = $4)
        RETURNING s.id AS "id: LoginSessionId",
            s.login_id AS "login_id: LoginId", l.user_name,
            l.user_host AS "user_host: Host"
        "#,
        refresh_token,
        now,
        expires_at,
        client_id,
    )
    .fetch_optional(executor)
    .await?;
    Ok(session.map(|session| {
        (
            session.id,
            session.login_id,
            UserRef::new(session.user_name, session.user_host),
        )
    }))
}

pub async fn insert_refresh_token(
    executor: impl PgExecutor<'_>,
    token: &str,
    session_id: LoginSessionId,
    issued_at: OffsetDateTime,
    expires_at: OffsetDateTime,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        INSERT INTO refresh_tokens (token, session_id, issued_at, expires_at)
        VALUES ($1, $2, $3, $4)
        "#,
        token,
        session_id as LoginSessionId,
        issued_at,
        expires_at,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Makes a refresh token expire at `expires_at`, unless it expires sooner.
pub async fn expire_refresh_token_by(
    executor: impl PgExecutor<'_>,
    token: &str,
    expires_at: OffsetDateTime,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        UPDATE refresh_tokens
        SET expires_at = LEAST(expires_at, $2)
        WHERE token = $1
        "#,
        token,
        expires_at,
    )
    .execute(executor)
    .await?;
    Ok(())
}

/// Delete all logins, sessions, and refresh tokens that have expired, and apps
/// that no longer have a session. Those are given a while to start one, since
/// they are connected first.
pub async fn delete_expired(pool: &DbPool) -> ApiResult<()> {
    sqlx::query!("DELETE FROM logins WHERE expires_at <= NOW()")
        .execute(pool)
        .await?;
    sqlx::query!("DELETE FROM sessions WHERE expires_at <= NOW()")
        .execute(pool)
        .await?;
    sqlx::query!("DELETE FROM refresh_tokens WHERE expires_at <= NOW()")
        .execute(pool)
        .await?;
    sqlx::query!(
        r#"
        DELETE FROM logins l
        WHERE kind = 'app' AND last_used_at < NOW() - INTERVAL '1 hour'
            AND NOT EXISTS (SELECT 1 FROM sessions WHERE login_id = l.id)
        "#,
    )
    .execute(pool)
    .await?;
    Ok(())
}

/// Delete one of a user's API tokens or apps, or their password, returning which
/// it was if it existed. Only linked accounts can lose their password, as their
/// manager can still log in.
pub async fn delete(
    pool: &DbPool,
    user_ref: &UserRef,
    login_id: LoginId,
) -> ApiResult<Option<LoginKind>> {
    let kind = sqlx::query_scalar!(
        r#"
        DELETE FROM logins
        WHERE id = $1 AND user_name = $2 AND user_host = $3
            AND (
                kind IN ('api_token', 'app')
                OR kind = 'password' AND EXISTS (
                    SELECT 1 FROM logins
                    WHERE user_name = $2 AND user_host = $3
                        AND kind = 'manager'
                )
            )
        RETURNING kind AS "kind: LoginKind"
        "#,
        login_id as LoginId,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_optional(pool)
    .await?;
    Ok(kind)
}

/// Delete one of a user's sessions, returning whether it existed.
pub async fn delete_session(
    pool: &DbPool,
    user_ref: &UserRef,
    session_id: LoginSessionId,
) -> ApiResult<bool> {
    let result = sqlx::query!(
        r#"
        DELETE FROM sessions s
        USING logins l
        WHERE s.id = $1 AND l.id = s.login_id
            AND l.user_name = $2 AND l.user_host = $3
        "#,
        session_id as LoginSessionId,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .execute(pool)
    .await?;
    Ok(result.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use runelink_types::LoginId;
    use time::Duration;

    use super::*;
    use crate::error::ApiError;

    async fn user(pool: &DbPool) -> UserRef {
        let user_ref = UserRef::new(
            format!("logins-test-{}", LoginId::new().as_uuid().simple()),
            Host::parse("localhost").unwrap(),
        );
        sqlx::query(
            "INSERT INTO users (name, host, role) VALUES ($1, $2, 'user')",
        )
        .bind(&user_ref.name)
        .bind(&user_ref.host)
        .execute(pool)
        .await
        .unwrap();
        user_ref
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn users_have_any_number_of_logins_and_only_manage_their_own() {
        let url = std::env::var("DATABASE_URL")
            .expect("Set DATABASE_URL to a migrated test database");
        let pool = DbPool::connect(&url).await.unwrap();
        let alice = user(&pool).await;
        let bob = user(&pool).await;
        let now = OffsetDateTime::now_utc();
        let hour = Duration::hours(1);

        // Users need no logins, such as those that an adapter manages.
        assert_eq!(get_by_user(&pool, &bob).await.unwrap(), []);
        assert!(get_password(&pool, &bob).await.is_err());

        insert_password(&pool, &alice, "hash").await.unwrap();
        assert!(insert_password(&pool, &alice, "other").await.is_err());
        let password = get_password(&pool, &alice).await.unwrap();

        let hash = |name: &str| format!("{name}{}", alice.name).into_bytes();
        let token = async |name: &str, expires_at| {
            insert_api_token(&pool, &alice, name, &hash(name), expires_at)
                .await
                .unwrap()
        };
        let valid = token("valid", None).await;
        let expired = token("expired", Some(now - hour)).await;
        let auth = use_api_token(&pool, &hash("valid")).await.unwrap();
        let auth = auth.unwrap();
        assert_eq!(auth.user_ref, alice);
        assert_eq!(auth.credential, Credential::ApiToken(valid.id));
        assert_eq!(use_api_token(&pool, &hash("expired")).await.unwrap(), None);

        // Expired logins are neither listed nor kept.
        let ids = async || {
            let logins = get_by_user(&pool, &alice).await.unwrap();
            logins.iter().map(|login| login.id).collect::<Vec<_>>()
        };
        assert_eq!(ids().await, [password.id, valid.id]);
        delete_expired(&pool).await.unwrap();
        assert_eq!(ids().await, [password.id, valid.id]);

        let session = async |expires_at| {
            insert_session(&pool, password.id, "client", None, now, expires_at)
                .await
                .unwrap()
        };
        let live = session(now + hour).await;
        let ended = session(now - hour).await;
        assert!(find_session(&pool, ended).await.unwrap().is_none());
        let live_auth = find_session(&pool, live).await.unwrap().unwrap();
        let gone = |credential| ClientAuth {
            user_ref: alice.clone(),
            credential,
        };
        let auths = [
            auth,
            gone(Credential::ApiToken(expired.id)),
            live_auth,
            gone(Credential::Session(ended)),
        ];
        delete_expired(&pool).await.unwrap();
        let inactive = find_inactive(&pool, &auths).await.unwrap();
        assert_eq!(inactive, [&auths[1], &auths[3]]);

        // Only the user themselves can rename a token, and only tokens.
        let rename = async |user_ref, login_id| {
            update_api_token(&pool, user_ref, login_id, "New name").await
        };
        for (user_ref, login_id) in [(&bob, valid.id), (&alice, password.id)] {
            let error = rename(user_ref, login_id).await.unwrap_err();
            assert!(matches!(error, ApiError::NotFound), "{error:?}");
        }
        let renamed = rename(&alice, valid.id).await.unwrap();
        assert_eq!(renamed.name.as_deref(), Some("New name"));

        // Only the user themselves can delete them, and not the password, as
        // nobody manages alice.
        assert_eq!(delete(&pool, &bob, valid.id).await.unwrap(), None);
        assert!(!delete_session(&pool, &bob, live).await.unwrap());
        assert_eq!(delete(&pool, &alice, password.id).await.unwrap(), None);
        insert_refresh_token(&pool, &alice.name, live, now, now + hour)
            .await
            .unwrap();
        let extend = async |now| {
            extend_session(&pool, &alice.name, None, now, now + hour)
                .await
                .unwrap()
        };
        assert_eq!(extend(now + hour).await, None);
        assert_eq!(extend(now).await, Some((live, password.id, alice.clone())));
        assert_eq!(
            delete(&pool, &alice, valid.id).await.unwrap(),
            Some(LoginKind::ApiToken)
        );
        assert!(delete_session(&pool, &alice, live).await.unwrap());
        let inactive = find_inactive(&pool, &auths).await.unwrap();
        assert_eq!(inactive.len(), auths.len());
        assert_eq!(extend(now).await, None);

        // Connecting an app again reuses its login, and only the app itself can
        // refresh its sessions.
        let app = upsert_app(&pool, &alice, "app-id", "App").await.unwrap();
        let again = upsert_app(&pool, &alice, "app-id", "New name").await;
        assert_eq!(again.unwrap(), app);
        let error = rename(&alice, app).await.unwrap_err();
        assert!(matches!(error, ApiError::NotFound), "{error:?}");
        let session =
            insert_session(&pool, app, "app-id", None, now, now + hour)
                .await
                .unwrap();
        insert_refresh_token(&pool, &alice.name, session, now, now + hour)
            .await
            .unwrap();
        let extend = async |client_id| {
            extend_session(&pool, &alice.name, client_id, now, now + hour)
                .await
                .unwrap()
        };
        assert_eq!(extend(None).await, None);
        assert_eq!(extend(Some("other-app")).await, None);
        let extended = Some((session, app, alice.clone()));
        assert_eq!(extend(Some("app-id")).await, extended);
        assert_eq!(
            delete(&pool, &alice, app).await.unwrap(),
            Some(LoginKind::App)
        );
        assert!(find_session(&pool, session).await.unwrap().is_none());

        for user_ref in [alice, bob] {
            sqlx::query("DELETE FROM users WHERE name = $1")
                .bind(&user_ref.name)
                .execute(&pool)
                .await
                .unwrap();
        }
    }
}
