use std::collections::HashMap;

use runelink_types::{
    Host, NewUser, User, UserRef, UserRole,
    invite::Timestamp,
    user::{UserAccount, UserProfile, UserUpdate},
};
use sqlx::{PgConnection, PgExecutor};
use time::OffsetDateTime;
use unicode_properties::{
    GeneralCategory, GeneralCategoryGroup, UnicodeGeneralCategory,
};

use crate::{
    auth_service::NAME_REUSE_DELAY,
    db::DbPool,
    error::{ApiError, ApiResult},
};

/// Insert a new user, unless the name was deleted less than
/// [`NAME_REUSE_DELAY`] ago or the display name is invalid.
pub async fn insert(
    conn: &mut PgConnection,
    new_user: &NewUser,
) -> ApiResult<User> {
    let display_name = new_user
        .display_name
        .as_deref()
        .map(normalize_display_name)
        .transpose()?;
    lock_user_name(conn, &new_user.name, &new_user.host).await?;
    let recently_deleted = sqlx::query_scalar!(
        r#"
        SELECT EXISTS (
            SELECT 1 FROM deleted_users
            WHERE name = $1 AND host = $2
                AND deleted_at > NOW() - make_interval(secs => $3)
        ) AS "exists!";
        "#,
        new_user.name,
        new_user.host.as_str(),
        NAME_REUSE_DELAY.as_seconds_f64(),
    )
    .fetch_one(&mut *conn)
    .await?;
    if recently_deleted {
        return Err(ApiError::Conflict(
            "This name was recently deleted; try again later".into(),
        ));
    }
    let user = sqlx::query_as!(
        User,
        r#"
        INSERT INTO users (name, host, display_name, role)
        VALUES ($1, $2, $3, $4)
        RETURNING
            name,
            host AS "host: Host",
            display_name,
            role AS "role: UserRole",
            created_at,
            updated_at,
            synced_at;
        "#,
        new_user.name,
        new_user.host.as_str(),
        display_name,
        new_user.role as UserRole,
    )
    .fetch_one(conn)
    .await?;
    Ok(user)
}

/// Serializes creating and deleting a user name until the transaction ends,
/// so a signup cannot miss a deletion's reservation that commits meanwhile.
async fn lock_user_name(
    conn: &mut PgConnection,
    name: &str,
    host: &Host,
) -> ApiResult<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("{name}@{host}"))
        .execute(conn)
        .await?;
    Ok(())
}

/// Store a remote user's record, unless a newer one is stored or their account
/// was deleted less than [`NAME_REUSE_DELAY`] ago, so that a request still in
/// flight cannot bring back what it fetched before that. A record of another
/// account with the name is never replaced, since its memberships would become
/// this one's (see `ops::users::forget_other_account`). Returns the record if
/// it was stored, without a display name this host would refuse.
pub async fn upsert_remote(
    conn: &mut PgConnection,
    remote_user: &User,
) -> ApiResult<Option<User>> {
    lock_user_name(conn, &remote_user.name, &remote_user.host).await?;
    let is_deleted = sqlx::query_scalar!(
        r#"
        SELECT EXISTS (
            SELECT 1 FROM deleted_users
            WHERE name = $1 AND host = $2 AND created_at = $3
                AND deleted_at > NOW() - make_interval(secs => $4)
        ) AS "exists!";
        "#,
        remote_user.name,
        remote_user.host.as_str(),
        remote_user.created_at,
        NAME_REUSE_DELAY.as_seconds_f64(),
    )
    .fetch_one(&mut *conn)
    .await?;
    if is_deleted {
        return Err(ApiError::Conflict("The user was deleted".into()));
    }
    let display_name = remote_user
        .display_name
        .as_deref()
        .and_then(|name| normalize_display_name(name).ok());
    let user = sqlx::query_as!(
        User,
        r#"
        INSERT INTO users (
            name, host, display_name, role, created_at, updated_at, synced_at
        )
        VALUES ($1, $2, $3, 'user', $4, $5, NOW())
        ON CONFLICT (name, host) DO UPDATE SET
            display_name = EXCLUDED.display_name,
            role = EXCLUDED.role,
            updated_at = EXCLUDED.updated_at,
            synced_at = EXCLUDED.synced_at
        WHERE users.updated_at <= EXCLUDED.updated_at
            AND users.created_at = EXCLUDED.created_at
        RETURNING
            name,
            host AS "host: Host",
            display_name,
            role AS "role: UserRole",
            created_at,
            updated_at,
            synced_at;
        "#,
        remote_user.name,
        remote_user.host.as_str(),
        display_name,
        remote_user.created_at,
        remote_user.updated_at,
    )
    .fetch_optional(conn)
    .await?;
    Ok(user)
}

/// The most characters a display name can have.
const MAX_DISPLAY_NAME_CHARS: usize = 64;

/// A display name, trimmed. Refuses names without a visible character, and
/// line breaks and invisible characters other than those that emoji and some
/// scripts join characters with.
fn normalize_display_name(name: &str) -> ApiResult<String> {
    let name = name.trim();
    // Letters, marks, and symbols that show nothing
    let is_blank = |c| {
        matches!(
            c,
            '\u{34f}'
                | '\u{115f}'
                | '\u{1160}'
                | '\u{17b4}'
                | '\u{17b5}'
                | '\u{2800}'
                | '\u{3164}'
                | '\u{ffa0}'
        )
    };
    let is_joiner =
        |c| matches!(c, '\u{200c}' | '\u{200d}' | '\u{e0020}'..='\u{e007f}');
    let error = if name.chars().any(|c| {
        is_blank(c)
            || !is_joiner(c)
                && matches!(
                    c.general_category(),
                    GeneralCategory::Control
                        | GeneralCategory::Format
                        | GeneralCategory::LineSeparator
                        | GeneralCategory::ParagraphSeparator
                        | GeneralCategory::Unassigned
                )
    }) {
        "Display name cannot have line breaks or invisible characters".into()
    } else if name.chars().all(|c| {
        is_joiner(c)
            || matches!(
                c.general_category_group(),
                GeneralCategoryGroup::Mark | GeneralCategoryGroup::Separator
            )
    }) {
        "Display name cannot be empty".into()
    } else if name.chars().count() > MAX_DISPLAY_NAME_CHARS {
        format!(
            "Display name cannot be longer than {MAX_DISPLAY_NAME_CHARS} characters"
        )
    } else {
        return Ok(name.into());
    };
    Err(ApiError::BadRequest(error))
}

/// The most characters a bio can have.
const MAX_BIO_CHARS: usize = 500;

/// A bio, trimmed, or `None` if nothing is left. Refuses control characters
/// other than line breaks, which become `\n`.
fn normalize_bio(bio: &str) -> ApiResult<Option<String>> {
    let bio = bio.trim().replace("\r\n", "\n");
    if bio.chars().any(|c| c.is_control() && c != '\n') {
        return Err(ApiError::BadRequest(
            "Bio cannot have control characters".into(),
        ));
    }
    if bio.chars().count() > MAX_BIO_CHARS {
        return Err(ApiError::BadRequest(format!(
            "Bio cannot be longer than {MAX_BIO_CHARS} characters"
        )));
    }
    Ok((!bio.is_empty()).then_some(bio))
}

/// Change a home user.
pub async fn update(
    pool: &DbPool,
    user_ref: &UserRef,
    update: UserUpdate,
) -> ApiResult<UserProfile> {
    if update == UserUpdate::default() {
        return get_profile(pool, user_ref.clone()).await;
    }
    let display_name = update
        .display_name
        .as_ref()
        .and_then(Option::as_deref)
        .map(normalize_display_name)
        .transpose()?;
    let bio = match update.bio.as_ref().and_then(Option::as_deref) {
        Some(bio) => normalize_bio(bio)?,
        None => None,
    };
    // Later than before even if the clock went back, so that peers keep it.
    let row = sqlx::query_as!(
        ProfileRow,
        r#"
        UPDATE users
        SET display_name = CASE WHEN $3 THEN $4 ELSE display_name END,
            bio = CASE WHEN $5 THEN $6 ELSE bio END,
            updated_at =
                GREATEST(NOW(), updated_at + INTERVAL '1 microsecond')
        WHERE name = $1 AND host = $2
        RETURNING
            name,
            host AS "host: Host",
            display_name,
            bio,
            role AS "role: UserRole",
            created_at,
            updated_at,
            synced_at;
        "#,
        user_ref.name,
        user_ref.host.as_str(),
        update.display_name.is_some(),
        display_name,
        update.bio.is_some(),
        bio,
    )
    .fetch_one(pool)
    .await?;
    Ok(row.into())
}

struct ProfileRow {
    name: String,
    host: Host,
    display_name: Option<String>,
    bio: Option<String>,
    role: UserRole,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
    synced_at: Option<OffsetDateTime>,
}

impl From<ProfileRow> for UserProfile {
    fn from(row: ProfileRow) -> Self {
        Self {
            user: User {
                name: row.name,
                host: row.host,
                display_name: row.display_name,
                role: row.role,
                created_at: row.created_at,
                updated_at: row.updated_at,
                synced_at: row.synced_at,
            },
            bio: row.bio,
        }
    }
}

/// A home user with their profile. Records of remote users have no bio.
pub async fn get_profile(
    executor: impl PgExecutor<'_>,
    user_ref: UserRef,
) -> ApiResult<UserProfile> {
    let row = sqlx::query_as!(
        ProfileRow,
        r#"
        SELECT
            name,
            host AS "host: Host",
            display_name,
            bio,
            role AS "role: UserRole",
            created_at,
            updated_at,
            synced_at
        FROM users
        WHERE name = $1 AND host = $2;
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_one(executor)
    .await?;
    Ok(row.into())
}

pub async fn get_all(pool: &DbPool) -> ApiResult<Vec<User>> {
    let users = sqlx::query_as!(
        User,
        r#"
        SELECT
            name,
            host AS "host: Host",
            display_name,
            role AS "role: UserRole",
            created_at,
            updated_at,
            synced_at
        FROM users;
        "#
    )
    .fetch_all(pool)
    .await?;
    Ok(users)
}

/// Like [`get_by_ref`], with `None` for an unknown user.
pub async fn find_by_ref(
    executor: impl PgExecutor<'_>,
    user_ref: UserRef,
) -> ApiResult<Option<User>> {
    match get_by_ref(executor, user_ref).await {
        Ok(user) => Ok(Some(user)),
        Err(ApiError::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

pub async fn get_by_ref(
    executor: impl PgExecutor<'_>,
    user_ref: UserRef,
) -> ApiResult<User> {
    let user = sqlx::query_as!(
        User,
        r#"
        SELECT
            name,
            host AS "host: Host",
            display_name,
            role AS "role: UserRole",
            created_at,
            updated_at,
            synced_at
        FROM users
        WHERE name = $1 AND host = $2;
        "#,
        user_ref.name,
        user_ref.host.as_str(),
    )
    .fetch_one(executor)
    .await?;
    Ok(user)
}

/// The names of `host`'s users that this host has records of, and when their
/// accounts were created.
pub async fn get_accounts_from(
    executor: impl PgExecutor<'_>,
    host: &Host,
) -> ApiResult<HashMap<String, Timestamp>> {
    let rows = sqlx::query!(
        "SELECT name, created_at FROM users WHERE host = $1",
        host.as_str(),
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| (row.name, Timestamp(row.created_at)))
        .collect())
}

/// The accounts of `host`'s users, out of the given ones, that are recorded as
/// deleted.
pub async fn get_deleted(
    executor: impl PgExecutor<'_>,
    host: &Host,
    accounts: HashMap<String, Timestamp>,
) -> ApiResult<Vec<UserAccount>> {
    let (names, dates): (Vec<_>, Vec<_>) = accounts
        .into_iter()
        .map(|(name, Timestamp(created_at))| (name, created_at))
        .unzip();
    let rows = sqlx::query!(
        r#"
        SELECT name, created_at
        FROM deleted_users
        JOIN UNNEST($2::TEXT[], $3::TIMESTAMPTZ[]) AS listed(name, created_at)
            USING (name, created_at)
        WHERE host = $1;
        "#,
        host.as_str(),
        &names,
        &dates,
    )
    .fetch_all(executor)
    .await?;
    Ok(rows
        .into_iter()
        .map(|row| UserAccount {
            user_ref: UserRef::new(row.name, host.clone()),
            created_at: row.created_at,
        })
        .collect())
}

/// Delete an account and record the deletion, which blocks reusing a home
/// user's name, or recreating a remote user's record, for [`NAME_REUSE_DELAY`].
pub async fn delete(pool: &DbPool, account: &UserAccount) -> ApiResult<()> {
    let UserRef { name, host } = &account.user_ref;
    let mut tx = pool.begin().await?;
    lock_user_name(&mut tx, name, host).await?;
    sqlx::query!(
        "DELETE FROM users WHERE name = $1 AND host = $2 AND created_at = $3",
        name,
        host.as_str(),
        account.created_at,
    )
    .execute(&mut *tx)
    .await?;
    insert_deleted(&mut tx, account).await?;
    tx.commit().await?;
    Ok(())
}

/// Record a remote user's account as deleted without deleting its record yet,
/// so that [`upsert_remote`] refuses it from now on. Its host's records past
/// [`NAME_REUSE_DELAY`] are removed along the way. Those of home users are kept,
/// to tell peers that missed the deletion.
pub async fn mark_deleted(
    pool: &DbPool,
    account: &UserAccount,
) -> ApiResult<()> {
    let UserRef { name, host } = &account.user_ref;
    // Outside the transaction, so concurrent deletions never lock the same
    // expired rows while holding different name locks.
    sqlx::query!(
        r#"
        DELETE FROM deleted_users
        WHERE host = $1 AND deleted_at <= NOW() - make_interval(secs => $2);
        "#,
        host.as_str(),
        NAME_REUSE_DELAY.as_seconds_f64(),
    )
    .execute(pool)
    .await?;
    let mut tx = pool.begin().await?;
    lock_user_name(&mut tx, name, host).await?;
    insert_deleted(&mut tx, account).await?;
    tx.commit().await?;
    Ok(())
}

/// Record an account as deleted, unless it is already, and delete the user's
/// unused invites, which would otherwise work for whoever takes the name next.
async fn insert_deleted(
    conn: &mut PgConnection,
    account: &UserAccount,
) -> ApiResult<()> {
    let UserRef { name, host } = &account.user_ref;
    let inserted = sqlx::query!(
        r#"
        INSERT INTO deleted_users (name, host, created_at) VALUES ($1, $2, $3)
        ON CONFLICT (name, host, created_at) DO NOTHING;
        "#,
        name,
        host.as_str(),
        account.created_at,
    )
    .execute(&mut *conn)
    .await?
    .rows_affected();
    // Later invites may be for the name's next account.
    if inserted > 0 {
        super::invites::delete_unused_for(conn, &account.user_ref).await?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bios_are_plain_text_with_line_breaks() {
        for (bio, expected) in [
            (" Hi!\r\n\nI like trains.\n", Some("Hi!\n\nI like trains.")),
            (" \n ", None),
        ] {
            assert_eq!(normalize_bio(bio).unwrap().as_deref(), expected);
        }
        assert!(normalize_bio(&"é".repeat(MAX_BIO_CHARS)).is_ok());
        for bio in ["é".repeat(MAX_BIO_CHARS + 1), "a\0b".into()] {
            assert!(normalize_bio(&bio).is_err(), "{bio:?}");
        }
    }

    #[test]
    fn display_names_are_one_visible_line() {
        for name in [
            "Alice K",
            "\u{5e9}\u{5dc}\u{5d5}\u{5dd}",
            "\u{645}\u{6cc}\u{200c}\u{62e}",
            "\u{1f469}\u{200d}\u{1f4bb}",
            "\u{2764}\u{fe0f}",
            &"\u{1f600}".repeat(64),
        ] {
            let padded = format!("  {name}\n");
            assert_eq!(normalize_display_name(&padded).unwrap(), name);
        }
        for name in [
            "",
            " \u{a0}",
            "\u{200d}\u{fe0f}",
            "a\nb",
            "a\tb",
            "a\u{202e}b",
            "a\u{200b}b",
            "\u{3164}",
            "a\u{34f}b",
            "a\u{17b5}b",
            "\u{2065}",
            "\u{301}",
            "a\u{fff9}b",
            &"a".repeat(65),
        ] {
            assert!(normalize_display_name(name).is_err(), "{name:?}");
        }
    }
}
