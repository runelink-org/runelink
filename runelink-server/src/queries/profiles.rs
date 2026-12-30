//! The profiles that servers and DM channels show in place of the ones of
//! users' accounts.

use runelink_types::{
    channel::TextChannelOwner,
    profile::{FullProfile, NewProfile, ProfileId, ProfileUpdate},
    server::ServerId,
    user::UserRef,
};
use sqlx::{PgConnection, PgExecutor, types::Json};
use time::OffsetDateTime;

use super::{
    channels::owner_ids,
    users::{MAX_DISPLAY_NAME_CHARS, normalize_bio, normalize_display_name},
};
use crate::error::{ApiError, ApiResult};

/// The most characters a message profile's display name can have, which fits
/// a name along with an email address.
const MAX_MESSAGE_DISPLAY_NAME_CHARS: usize = 256;

/// Insert a message profile.
pub async fn insert(
    executor: impl PgExecutor<'_>,
    owner: TextChannelOwner,
    new_profile: &NewProfile,
) -> ApiResult<FullProfile> {
    let display_name = normalize_display_name(
        &new_profile.display_name,
        MAX_MESSAGE_DISPLAY_NAME_CHARS,
    )?;
    let bio = normalize_bio(new_profile.bio.as_deref())?;
    let (server_id, dm_channel_id) = owner_ids(owner);
    let Json(profile) = sqlx::query_scalar!(
        r#"
        INSERT INTO profiles (server_id, dm_channel_id, display_name, bio)
        VALUES ($1, $2, $3, $4)
        RETURNING to_jsonb(profiles) AS "profile!: Json<FullProfile>"
        "#,
        server_id,
        dm_channel_id,
        display_name,
        bio,
    )
    .fetch_one(executor)
    .await?;
    Ok(profile)
}

/// A server profile or message profile, and what it belongs to.
pub async fn get_by_id(
    executor: impl PgExecutor<'_>,
    profile_id: ProfileId,
) -> ApiResult<(TextChannelOwner, FullProfile)> {
    let row = sqlx::query!(
        r#"
        SELECT server_id, dm_channel_id,
            to_jsonb(p) AS "profile!: Json<FullProfile>"
        FROM profiles p
        WHERE id = $1
        "#,
        profile_id.as_uuid(),
    )
    .fetch_one(executor)
    .await?;
    let owner = super::channels::owner(row.server_id, row.dm_channel_id)?;
    Ok((owner, row.profile.0))
}

/// Whether an owner has a message profile. Members' own server profiles don't
/// count.
pub async fn is_message_profile(
    executor: impl PgExecutor<'_>,
    owner: TextChannelOwner,
    profile_id: ProfileId,
) -> ApiResult<bool> {
    let (server_id, dm_channel_id) = owner_ids(owner);
    let exists = sqlx::query_scalar!(
        r#"
        SELECT EXISTS (
            SELECT 1 FROM profiles
            WHERE id = $1 AND user_name IS NULL
                AND (server_id = $2 OR dm_channel_id = $3)
        ) AS "exists!"
        "#,
        profile_id.as_uuid(),
        server_id,
        dm_channel_id,
    )
    .fetch_one(executor)
    .await?;
    Ok(exists)
}

/// Change a message profile.
pub async fn update(
    executor: impl PgExecutor<'_>,
    profile_id: ProfileId,
    update: &ProfileUpdate,
) -> ApiResult<FullProfile> {
    let display_name = match &update.display_name {
        Some(Some(name)) => Some(normalize_display_name(
            name,
            MAX_MESSAGE_DISPLAY_NAME_CHARS,
        )?),
        Some(None) => {
            return Err(ApiError::invalid_field(
                "display_name",
                "Message profiles need a display name",
            ));
        }
        None => None,
    };
    let bio = normalize_bio(update.bio.as_ref().and_then(Option::as_deref))?;
    // Later than before even if the clock went back, so that clients keep it
    let Json(profile) = sqlx::query_scalar!(
        r#"
        UPDATE profiles
        SET display_name = COALESCE($2, display_name),
            bio = CASE WHEN $3 THEN $4 ELSE bio END,
            updated_at =
                GREATEST(NOW(), updated_at + INTERVAL '1 microsecond')
        WHERE id = $1 AND user_name IS NULL
        RETURNING to_jsonb(profiles) AS "profile!: Json<FullProfile>"
        "#,
        profile_id.as_uuid(),
        display_name,
        update.bio.is_some(),
        bio,
    )
    .fetch_one(executor)
    .await?;
    Ok(profile)
}

/// Change a member's server profile, creating it if needed, or deleting it if
/// nothing is left in it.
pub async fn update_member(
    conn: &mut PgConnection,
    server_id: ServerId,
    user_ref: &UserRef,
    update: &ProfileUpdate,
) -> ApiResult<()> {
    let display_name = update
        .display_name
        .as_ref()
        .and_then(Option::as_deref)
        .map(|name| normalize_display_name(name, MAX_DISPLAY_NAME_CHARS))
        .transpose()?;
    let bio = normalize_bio(update.bio.as_ref().and_then(Option::as_deref))?;
    sqlx::query!(
        r#"
        INSERT INTO profiles AS p (
            server_id, user_name, user_host, display_name, bio
        )
        VALUES ($1, $2, $3, $5, $7)
        ON CONFLICT (user_name, user_host, server_id) DO UPDATE SET
            display_name = CASE WHEN $4 THEN $5 ELSE p.display_name END,
            bio = CASE WHEN $6 THEN $7 ELSE p.bio END,
            updated_at =
                GREATEST(NOW(), p.updated_at + INTERVAL '1 microsecond')
        "#,
        server_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
        update.display_name.is_some(),
        display_name,
        update.bio.is_some(),
        bio,
    )
    .execute(&mut *conn)
    .await?;
    sqlx::query!(
        r#"
        DELETE FROM profiles
        WHERE server_id = $1 AND user_name = $2 AND user_host = $3
            AND display_name IS NULL AND bio IS NULL
        "#,
        server_id.as_uuid(),
        user_ref.name,
        user_ref.host.as_str(),
    )
    .execute(conn)
    .await?;
    Ok(())
}

/// Delete the message profiles that no message links to, unless they were
/// changed after `changed_before`, as those may be for a message that is about
/// to be sent. This fails if one is linked to meanwhile.
pub async fn delete_unused(
    executor: impl PgExecutor<'_>,
    changed_before: OffsetDateTime,
) -> ApiResult<()> {
    sqlx::query!(
        r#"
        DELETE FROM profiles p
        WHERE user_name IS NULL AND updated_at < $1
            AND NOT EXISTS (SELECT 1 FROM messages WHERE profile_id = p.id)
        "#,
        changed_before,
    )
    .execute(executor)
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn cleanup_keeps_profiles_in_use_or_recently_changed() {
        // Everything is rolled back once the transaction is dropped
        let pool = sqlx::PgPool::connect(
            &std::env::var("DATABASE_URL")
                .expect("Set DATABASE_URL to a migrated test database"),
        )
        .await
        .unwrap();
        let mut tx = pool.begin().await.unwrap();
        let server_id: Uuid = sqlx::query_scalar(
            "INSERT INTO servers (title, visibility, discoverable)
            VALUES ('test', 'public', TRUE) RETURNING id",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let owner = TextChannelOwner::Server(server_id.into());
        let mut ids = Vec::new();
        for name in ["unused", "used", "recent"] {
            let new_profile = NewProfile {
                display_name: name.into(),
                bio: None,
            };
            let profile = insert(&mut *tx, owner, &new_profile).await.unwrap();
            ids.push(profile.profile.id.as_uuid());
        }
        sqlx::query(
            "UPDATE profiles SET updated_at = NOW() - INTERVAL '2 hours'
            WHERE id = ANY($1)",
        )
        .bind(&ids[..2])
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::query(
            "WITH channel AS (
                INSERT INTO text_channels DEFAULT VALUES RETURNING id
            )
            INSERT INTO messages (text_channel_id, body, profile_id)
            SELECT id, 'text', $1 FROM channel",
        )
        .bind(ids[1])
        .execute(&mut *tx)
        .await
        .unwrap();

        let changed_before = OffsetDateTime::now_utc() - time::Duration::HOUR;
        delete_unused(&mut *tx, changed_before).await.unwrap();
        let left: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM profiles WHERE server_id = $1")
                .bind(server_id)
                .fetch_all(&mut *tx)
                .await
                .unwrap();
        assert!(!left.contains(&ids[0]));
        assert!(left.contains(&ids[1]) && left.contains(&ids[2]));
    }
}
