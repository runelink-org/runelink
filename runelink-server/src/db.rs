use sqlx::{Connection, Pool, Postgres, Transaction, postgres::PgPoolOptions};
use std::time::Duration;

use crate::{
    config::HostConfig,
    error::{ApiError, ApiResult},
};

pub type DbPool = Pool<Postgres>;

/// How long a pooled connection may be idle before it is checked again. The
/// database suspends, dropping its connections, only after minutes without
/// use. A connection used more recently can fail one request if the database
/// restarts.
const CHECK_AFTER_IDLE: Duration = Duration::from_secs(30);

/// Begin a read-only transaction whose reads all see one snapshot.
pub async fn begin_snapshot(
    pool: &DbPool,
) -> sqlx::Result<Transaction<'static, Postgres>> {
    pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
}

pub async fn get_pool(config: &HostConfig) -> sqlx::Result<DbPool> {
    PgPoolOptions::new()
        .max_connections(50)
        // Includes checking idle connections and reconnecting. Allow time for
        // a suspended database to wake up before failing the request.
        .acquire_timeout(Duration::from_secs(15))
        // Avoids a round trip each time a connection is taken from the pool
        .test_before_acquire(false)
        .before_acquire(|connection, meta| {
            Box::pin(async move {
                if meta.idle_for > CHECK_AFTER_IDLE {
                    connection.ping().await?;
                }
                Ok(true)
            })
        })
        .connect(&config.database_url)
        .await
}

/// Now, at the database's microsecond precision, so that a time stored and
/// read back, or sent to peers, compares equal.
pub fn now() -> time::OffsetDateTime {
    to_microseconds(time::OffsetDateTime::now_utc())
}

/// A time at the database's precision.
pub fn to_microseconds(time: time::OffsetDateTime) -> time::OffsetDateTime {
    time.replace_nanosecond(time.nanosecond() / 1_000 * 1_000)
        .expect("truncating nanoseconds keeps them in range")
}

/// Whether the database can store a time as it is, which it does in UTC to
/// the microsecond, and give it back in RFC 3339, which only has years 0 to
/// 9999. A time with an offset may be past those in UTC.
pub fn is_storable(time: time::OffsetDateTime) -> bool {
    time.nanosecond().is_multiple_of(1_000)
        && time
            .checked_to_offset(time::UtcOffset::UTC)
            .is_some_and(|utc| (0..=9999).contains(&utc.year()))
}

/// An expiry as the database stores it, failing if it can't.
pub fn storable_expiry(
    expires_at: time::OffsetDateTime,
) -> ApiResult<time::OffsetDateTime> {
    let expires_at = to_microseconds(expires_at);
    if !is_storable(expires_at) {
        return Err(ApiError::BadRequest(
            "The expiration must be between the years 0 and 9999".into(),
        ));
    }
    Ok(expires_at)
}
