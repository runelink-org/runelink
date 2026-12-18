//! Read positions, which a user's home host keeps for every text channel they
//! are in, and which only the user sees. The hosts of remote text channels
//! check positions there and summarize what comes after them.

use std::collections::{HashMap, HashSet};

use futures_util::future::join_all;
use runelink_types::{
    channel::{TextChannelId, TextChannelRef},
    host::Host,
    message::{Message, MessageRef},
    read_position::{
        OwnedReadPosition, ReadPosition, ReadPositionSummary,
        UNREAD_COUNT_LIMIT,
    },
    thread::ServerThreadRef,
    user::UserRef,
    ws::{ClientWsUpdate, FederationWsReply, FederationWsRequest},
};

use super::federation;
use crate::{
    auth::Session,
    config::Locality,
    error::{ApiError, ApiResult},
    queries::{self, read_positions::PositionWrite},
    state::AppState,
};

/// The session's user, whose read positions it reads and moves.
fn reader(session: &Session) -> ApiResult<&UserRef> {
    session.user_ref.as_ref().ok_or_else(|| {
        ApiError::AuthError("Read positions belong to a user".into())
    })
}

/// How far ahead of this host's clock a peer's message may be.
const MAX_CLOCK_SKEW: time::Duration = time::Duration::minutes(5);

/// Summaries of the session user's read positions in every text channel of
/// the servers and DM channels they are in. Channels on hosts that can't be
/// reached are left out.
pub async fn get_all(
    state: &AppState,
    session: &Session,
) -> ApiResult<Vec<ReadPositionSummary>> {
    let user_ref = reader(session)?;
    let local_host = state.config.public_host();
    let mut by_host = HashMap::<Host, Vec<ReadPosition>>::new();
    for host in queries::memberships::get_remote_hosts_for_user(
        &*state.db_pool,
        user_ref,
    )
    .await?
    {
        by_host.entry(host).or_default();
    }
    let failed =
        backfill(state, session, user_ref, |host| by_host.contains_key(host))
            .await?;
    let mut local_positions = Vec::new();
    for position in queries::read_positions::get_by_user(
        &*state.db_pool,
        local_host,
        user_ref,
    )
    .await?
    {
        match state.config.locality(&position.text_channel_ref.host) {
            Locality::Local => local_positions.push(position),
            Locality::Remote(host) => {
                by_host.entry(host.clone()).or_default().push(position)
            }
        }
    }
    for (host, error) in failed {
        log::warn!(
            "Leaving out read positions on {host}, which failed to start: {error}"
        );
        by_host.remove(&host);
    }
    let mut summaries = queries::read_positions::get_summaries(
        &*state.db_pool,
        local_host,
        user_ref,
        &local_positions,
        None,
    )
    .await?;
    let remote = join_all(by_host.into_iter().map(
        |(host, read_positions)| async move {
            let result =
                remote_summaries(state, session, &host, read_positions, None)
                    .await;
            (host, result)
        },
    ))
    .await;
    for (host, result) in remote {
        match result {
            Ok(remote) => summaries.extend(remote),
            Err(error) => log::warn!(
                "Leaving out read positions on {host}, which failed: {error}"
            ),
        }
    }
    Ok(summaries)
}

/// A summary of the session user's read position in a text channel of a
/// server or DM channel they are in.
pub async fn get_by_text_channel(
    state: &AppState,
    session: &Session,
    text_channel_ref: &TextChannelRef,
) -> ApiResult<ReadPositionSummary> {
    let user_ref = reader(session)?;
    let failed = backfill(state, session, user_ref, |host| {
        *host == text_channel_ref.host
    })
    .await?;
    if let Some((_, error)) = failed.into_iter().next() {
        return Err(error);
    }
    let read_positions = queries::read_positions::get(
        &*state.db_pool,
        state.config.public_host(),
        user_ref,
        text_channel_ref,
    )
    .await?
    .into_iter()
    .collect::<Vec<_>>();
    let summaries = match state.config.locality(&text_channel_ref.host) {
        Locality::Local => {
            queries::read_positions::get_summaries(
                &*state.db_pool,
                &text_channel_ref.host,
                user_ref,
                &read_positions,
                Some(text_channel_ref.id),
            )
            .await?
        }
        Locality::Remote(host) => {
            remote_summaries(
                state,
                session,
                host,
                read_positions,
                Some(text_channel_ref.id),
            )
            .await?
        }
    };
    summaries.into_iter().next().ok_or(ApiError::NotFound)
}

/// Start the session user's positions at the latest message, as of when this
/// host started keeping read positions, in text channels on the hosts that
/// `is_wanted` picks, out of those the user was in servers or DM channels of
/// then. Only those hosts know the messages. Returns the hosts that failed,
/// which are asked again next time.
async fn backfill(
    state: &AppState,
    session: &Session,
    user_ref: &UserRef,
    is_wanted: impl Fn(&Host) -> bool,
) -> ApiResult<Vec<(Host, ApiError)>> {
    let backfills =
        queries::read_positions::get_backfills(&*state.db_pool, user_ref)
            .await?;
    let failed = join_all(
        backfills
            .into_iter()
            .filter(|(host, _)| is_wanted(host))
            .map(|(host, before)| async move {
                backfill_host(state, session, user_ref, &host, before)
                    .await
                    .err()
                    .map(|error| (host, error))
            }),
    )
    .await;
    Ok(failed.into_iter().flatten().collect())
}

/// Clients aren't told, since the read that starts these gives them.
async fn backfill_host(
    state: &AppState,
    session: &Session,
    user_ref: &UserRef,
    host: &Host,
    before: time::OffsetDateTime,
) -> ApiResult<()> {
    let latest = federation::request!(
        state,
        host,
        Some(session),
        FederationWsRequest::ReadPositionsGetLatest { before },
        FederationWsReply::ReadPositionsGetLatest(positions) => positions
    )?;
    for position in &latest {
        check_owned(host, position)?;
        if position.read_position.message.created_at > before {
            return Err(ApiError::Internal(format!(
                "{host} gave read positions after {before}"
            )));
        }
    }
    for position in &latest {
        // The membership may have just gone
        match queries::read_positions::upsert_remote(
            &*state.db_pool,
            user_ref,
            position,
            PositionWrite::Advance,
        )
        .await
        {
            Ok(_) | Err(ApiError::NotFound) => {}
            Err(error) => return Err(error),
        }
    }
    queries::read_positions::delete_backfill(&*state.db_pool, user_ref, host)
        .await
}

/// Summaries from a remote host, which counts the messages there, with the
/// read positions this host keeps.
async fn remote_summaries(
    state: &AppState,
    session: &Session,
    host: &Host,
    read_positions: Vec<ReadPosition>,
    text_channel_id: Option<TextChannelId>,
) -> ApiResult<Vec<ReadPositionSummary>> {
    let read_messages = read_positions
        .iter()
        .map(|position| (position.text_channel_ref.id, position.message))
        .collect::<HashMap<_, _>>();
    let mut summaries = federation::request!(
        state,
        host,
        Some(session),
        FederationWsRequest::ReadPositionsGetSummaries {
            read_positions,
            text_channel_id,
        },
        FederationWsReply::ReadPositionsGetSummaries(summaries) => summaries
    )?;
    let mut seen = HashSet::new();
    summaries.retain(|summary| {
        let id = summary.text_channel_ref.id;
        text_channel_id.is_none_or(|wanted| id == wanted) && seen.insert(id)
    });
    for summary in &mut summaries {
        summary.read_message =
            read_messages.get(&summary.text_channel_ref.id).copied();
        summary.unread_count = summary.unread_count.min(UNREAD_COUNT_LIMIT);
    }
    // Catches up on latest messages that weren't relayed, such as while the
    // host was disconnected
    note_remote_latest_messages(
        state,
        host,
        summaries.iter().filter_map(|summary| {
            let message = summary.latest_message?;
            Some((summary.text_channel_ref.id, message.created_at))
        }),
    )
    .await;
    Ok(summaries)
}

/// Note when the latest messages in text channels on a peer were created, so
/// that its DM channels are listed by them. Times that can't be stored, or are
/// so far ahead that later messages could never pass them, are ignored. A
/// failure is only logged, as the next message or summary catches up.
pub async fn note_remote_latest_messages(
    state: &AppState,
    host: &Host,
    latest: impl IntoIterator<Item = (TextChannelId, time::OffsetDateTime)>,
) {
    let max = time::OffsetDateTime::now_utc() + MAX_CLOCK_SKEW;
    let latest = latest
        .into_iter()
        .filter(|(_, time)| is_storable(*time) && *time <= max)
        .collect::<Vec<_>>();
    if latest.is_empty() {
        return;
    }
    if let Err(error) = queries::dm_channels::note_remote_latest_messages(
        &*state.db_pool,
        host,
        &latest,
    )
    .await
    {
        log::warn!("Failed to note the latest messages on {host}: {error}");
    }
}

/// Move the session user's read position in a message's text channel to the
/// message, unless it is already past it, and tell their clients if it
/// moved. Returns where the position ends up. In a thread, only members have
/// positions, so reading one doesn't join it, and fails for others.
pub async fn set(
    state: &AppState,
    session: &Session,
    message_ref: &MessageRef,
) -> ApiResult<ReadPosition> {
    write(state, session, message_ref, PositionWrite::Advance)
        .await?
        .ok_or(ApiError::NotFound)
}

/// Write the session user's read position at a message as `write` allows,
/// and tell their clients if it changed. Returns where the position ends up,
/// if it has one.
async fn write(
    state: &AppState,
    session: &Session,
    message_ref: &MessageRef,
    write: PositionWrite,
) -> ApiResult<Option<ReadPosition>> {
    let user_ref = reader(session)?;
    let pool = &*state.db_pool;
    let (requested, moved) = match state.config.locality(&message_ref.host) {
        Locality::Local => {
            let position = queries::read_positions::locate(
                pool,
                &message_ref.host,
                message_ref.id,
            )
            .await?;
            let moved = queries::read_positions::upsert_local(
                pool, user_ref, &position, write,
            )
            .await?;
            (position, moved)
        }
        Locality::Remote(host) => {
            let position = federation::request!(
                state,
                host,
                Some(session),
                FederationWsRequest::ReadPositionsLocate {
                    message_id: message_ref.id,
                },
                FederationWsReply::ReadPositionsLocate(position) => position
            )?;
            check_owned(host, &position)?;
            if position.read_position.message.id != message_ref.id {
                return Err(ApiError::Internal(format!(
                    "{host} located the wrong message"
                )));
            }
            let moved = queries::read_positions::upsert_remote(
                pool, user_ref, &position, write,
            )
            .await?;
            (position, moved)
        }
    };
    if let Some(position) = moved {
        notify(state, user_ref, vec![position.clone()]).await;
        return Ok(Some(position));
    }
    // Already there or past it
    let current = queries::read_positions::get(
        pool,
        state.config.public_host(),
        user_ref,
        &requested.read_position.text_channel_ref,
    )
    .await?;
    if current.is_none() && requested.thread_id.is_some() {
        return Err(ApiError::BadRequest(
            "Join the thread to keep a read position in it".into(),
        ));
    }
    Ok(current)
}

/// Join the author to the thread of a message they just sent, if it is in one
/// they aren't in, and with `mark_read`, move their read position to it.
/// Without `mark_read`, positions in other text channels are left as they
/// are. A remote message takes another round trip, so moving a position that
/// exists is done in the background, which may finish after replying, and
/// never starts one, so that it can't undo a leave meanwhile. Joining is done
/// before replying. The message was sent either way, so failures are only
/// logged.
pub async fn mark_sent(
    state: &AppState,
    session: &Session,
    message: &Message,
    mark_read: bool,
) {
    let has_position = match reader(session) {
        Ok(user_ref) => queries::read_positions::get(
            &*state.db_pool,
            state.config.public_host(),
            user_ref,
            &message.text_channel_ref(),
        )
        .await
        .is_ok_and(|position| position.is_some()),
        Err(_) => false,
    };
    let in_background =
        state.config.locality(&message.host).is_remote() && has_position;
    if in_background && !mark_read {
        return;
    }
    let (state, session) = (state.clone(), session.clone());
    let message_ref = message.to_ref();
    let text_channel_ref = message.text_channel_ref();
    let mark = async move {
        let result = if in_background {
            write(&state, &session, &message_ref, PositionWrite::Advance).await
        } else if mark_read {
            write(&state, &session, &message_ref, PositionWrite::JoinOrAdvance)
                .await
        } else {
            join_sent(&state, &session, &message_ref, &text_channel_ref).await
        };
        if let Err(error) = result {
            log::warn!(
                "Failed to mark {message_ref} read after sending it: {error}"
            );
        }
    };
    if in_background {
        tokio::spawn(mark);
    } else {
        mark.await;
    }
}

/// Join the author to the thread of a message they sent, if it is in one.
/// Joining never moves a position, so only a missing one needs the message
/// located, which saves a round trip in almost every other text channel.
async fn join_sent(
    state: &AppState,
    session: &Session,
    message_ref: &MessageRef,
    text_channel_ref: &TextChannelRef,
) -> ApiResult<Option<ReadPosition>> {
    let current = queries::read_positions::get(
        &*state.db_pool,
        state.config.public_host(),
        reader(session)?,
        text_channel_ref,
    )
    .await?;
    if current.is_some() {
        return Ok(current);
    }
    write(state, session, message_ref, PositionWrite::Join).await
}

/// Store the read positions that a home user starts with in the text
/// channels of a server or DM channel on `host`, which they just joined, and
/// tell their clients.
pub async fn store_seeded(
    state: &AppState,
    host: &Host,
    user_ref: &UserRef,
    read_positions: &[OwnedReadPosition],
) -> ApiResult<()> {
    if state.config.locality(&user_ref.host).is_remote() {
        return Err(ApiError::BadRequest(format!(
            "{user_ref} isn't a user of this host"
        )));
    }
    for position in read_positions {
        check_owned(host, position)?;
    }
    let mut tx = state.db_pool.begin().await?;
    let mut moved = Vec::new();
    for position in read_positions {
        moved.extend(
            queries::read_positions::upsert_remote(
                &mut *tx,
                user_ref,
                position,
                PositionWrite::Advance,
            )
            .await?,
        );
    }
    tx.commit().await?;
    if !moved.is_empty() {
        notify(state, user_ref, moved).await;
    }
    Ok(())
}

/// Join the session user to a thread at `position`, its latest message, and
/// tell their clients. Joining a thread they are in already changes nothing.
pub async fn join(
    state: &AppState,
    session: &Session,
    position: &OwnedReadPosition,
) -> ApiResult<()> {
    let user_ref = reader(session)?;
    let host = &position.read_position.text_channel_ref.host;
    let joined = match state.config.locality(host) {
        Locality::Local => {
            queries::read_positions::upsert_local(
                &*state.db_pool,
                user_ref,
                position,
                PositionWrite::Join,
            )
            .await?
        }
        Locality::Remote(host) => {
            check_owned(host, position)?;
            queries::read_positions::upsert_remote(
                &*state.db_pool,
                user_ref,
                position,
                PositionWrite::Join,
            )
            .await?
        }
    };
    if let Some(position) = joined {
        notify(state, user_ref, vec![position]).await;
    }
    Ok(())
}

/// Drop the session user's read position in a thread, which leaves it, and
/// tell their clients. This host knows the thread of each position, so it
/// doesn't ask the thread's host. Leaving a thread they aren't in changes
/// nothing.
pub async fn leave(
    state: &AppState,
    session: &Session,
    thread_ref: &ServerThreadRef,
) -> ApiResult<()> {
    let user_ref = reader(session)?;
    let left = queries::read_positions::delete_by_thread(
        &*state.db_pool,
        state.config.public_host(),
        user_ref,
        thread_ref,
    )
    .await?;
    // Not in the thread
    let text_channel_ref = left.ok_or(ApiError::NotFound)?;
    let _ = state
        .client_ws_manager
        .send_update_to_users(
            [user_ref],
            ClientWsUpdate::ReadPositionsDeleted {
                text_channel_refs: vec![text_channel_ref],
            },
        )
        .await;
    Ok(())
}

/// Positions from a peer must be in its own text channels, with an owner that
/// matches the channel's kind, and not so far ahead that later messages could
/// never move them.
fn check_owned(host: &Host, position: &OwnedReadPosition) -> ApiResult<()> {
    let read_position = &position.read_position;
    if read_position.text_channel_ref.host != *host
        || !position.is_consistent()
        || !is_storable(read_position.message.created_at)
        || read_position.message.created_at
            > time::OffsetDateTime::now_utc() + MAX_CLOCK_SKEW
    {
        return Err(ApiError::Internal(format!(
            "{host} gave an invalid read position"
        )));
    }
    Ok(())
}

/// Whether the database can store a time, which it does in UTC, where a time
/// with an offset may be past the years it allows.
pub fn is_storable(time: time::OffsetDateTime) -> bool {
    time.checked_to_offset(time::UtcOffset::UTC).is_some()
}

/// Tell the user's clients that their read positions moved.
async fn notify(
    state: &AppState,
    user_ref: &UserRef,
    moved: Vec<ReadPosition>,
) {
    let _ = state
        .client_ws_manager
        .send_update_to_users(
            [user_ref],
            ClientWsUpdate::ReadPositionsUpdated(moved),
        )
        .await;
}

/// Auth requirements for read position operations.
pub mod auth {
    use super::*;
    use crate::{auth::Requirement as Req, ops::messages};

    /// Users read their own positions, and only in text channels of servers
    /// and DM channels they are in, which the summaries check.
    pub fn get() -> Req {
        Req::Client
    }

    /// Users move their own positions, to messages of servers and DM channels
    /// they are in. A remote message's host checks this.
    pub async fn set(
        state: &AppState,
        message_ref: &MessageRef,
    ) -> ApiResult<Req> {
        if state.config.locality(&message_ref.host).is_remote() {
            return Ok(Req::Client);
        }
        let location = queries::messages::get_location(
            &state.db_pool,
            &message_ref.host,
            message_ref.id,
        )
        .await?;
        Ok(messages::auth::owner_member(&location.host, location.owner)
            .client_only())
    }

    pub mod federated {
        use runelink_types::message::MessageId;

        use super::*;

        /// Members of the message's server or DM channel.
        pub async fn locate(
            state: &AppState,
            message_id: MessageId,
        ) -> ApiResult<Req> {
            messages::auth::federated::get_by_id(state, message_id).await
        }

        /// Hosts ask on behalf of their users, who get summaries and latest
        /// messages for the servers and DM channels they are in.
        pub fn get_for_member() -> Req {
            Req::Federation
        }
    }
}
