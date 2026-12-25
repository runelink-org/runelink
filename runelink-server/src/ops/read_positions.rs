//! Read positions, which a user's home host keeps for every text channel they
//! are in, with marks for messages after them that the user read on their
//! own, and which only the user sees. The hosts of remote text channels check
//! positions there and summarize what comes after them.

use std::collections::{HashMap, HashSet};

use futures_util::future::join_all;
use runelink_types::{
    channel::{ServerChannelId, TextChannelId, TextChannelRef},
    host::Host,
    message::{Message, MessageRef},
    read_position::{
        MessagePosition, OwnedReadPosition, ReadPosition, ReadPositionSummary,
        UNREAD_COUNT_LIMIT,
    },
    thread::{ServerThreadId, ServerThreadRef},
    user::UserRef,
    ws::{ClientWsUpdate, FederationWsReply, FederationWsRequest},
};

use super::federation;
use crate::{
    auth::Session,
    config::Locality,
    error::{ApiError, ApiResult},
    queries::{self, read_positions::PositionWrite},
    read_position_order::RemoteDeletions,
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
        None,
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
        if position.thread_id.is_some()
            || position
                .read_position
                .message
                .is_none_or(|message| message.created_at > before)
        {
            return Err(ApiError::Internal(format!(
                "{host} gave read positions after {before} or in threads"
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
            Ok(Some(moved)) => {
                drop_passed_marks(state, user_ref, &moved.text_channel_ref);
            }
            Ok(None) | Err(ApiError::NotFound) => {}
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
    let kept = read_positions
        .iter()
        .map(|position| (position.text_channel_ref.id, position.clone()))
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
    let threads = queries::read_positions::get_remote_threads(
        &*state.db_pool,
        reader(session)?,
        host,
    )
    .await?;
    let mut seen = HashSet::new();
    summaries.retain_mut(|summary| {
        let id = summary.text_channel_ref.id;
        attribute(summary, &threads)
            && text_channel_id.is_none_or(|wanted| id == wanted)
            && seen.insert(id)
    });
    for summary in &mut summaries {
        let position = kept.get(&summary.text_channel_ref.id);
        summary.read_message = position.and_then(|position| position.message);
        summary.read_marks = position
            .map(|position| position.marks.clone())
            .unwrap_or_default();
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

/// Whether a peer's summary of a text channel there can be kept, with the
/// thread and parent that this host stored for the user's position in it.
/// Only this host knows which threads the user is in, so the peer's are
/// replaced, and its thread summaries without a thread position here are
/// left out.
fn attribute(
    summary: &mut ReadPositionSummary,
    threads: &HashMap<TextChannelId, (ServerChannelId, ServerThreadId)>,
) -> bool {
    match threads.get(&summary.text_channel_ref.id) {
        Some(&(channel_id, thread_id)) => {
            summary.channel_id = Some(channel_id);
            summary.thread_id = Some(thread_id);
            true
        }
        None => summary.thread_id.is_none(),
    }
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
/// moved. Returns where the position ends up. In a thread,
/// only members have positions, so reading one doesn't join it, and fails for
/// others.
pub async fn set(
    state: &AppState,
    session: &Session,
    message_ref: &MessageRef,
) -> ApiResult<ReadPosition> {
    write(state, session, message_ref, PositionWrite::Advance)
        .await?
        .ok_or(ApiError::NotFound)
}

/// Mark a message read on its own for the session user, if it is after their
/// read position in its text channel, and tell their clients.
/// Returns where the position ends up, with its marks. A text channel where
/// they have no position starts one at no message, except a thread's, where
/// only members have positions.
pub async fn mark(
    state: &AppState,
    session: &Session,
    message_ref: &MessageRef,
) -> ApiResult<ReadPosition> {
    let user_ref = reader(session)?;
    let deletions = state.read_position_order.watch_deletions();
    let located = locate(state, session, message_ref).await?;
    let _writing = state.read_position_order.write(deletions, &located).await?;
    let text_channel_ref = &located.read_position.text_channel_ref;
    let message = located
        .read_position
        .message
        .ok_or_else(|| ApiError::Internal("Located no message".into()))?;
    let local_host = state.config.public_host();
    let mut start = located.clone();
    start.read_position.message = None;
    // In one transaction that keeps the position locked, so that a join or
    // leave meanwhile can't lose the mark or bring back a position that was
    // just dropped. Starting at no message moves nothing, so there are no
    // passed marks to drop.
    let mut tx = state.db_pool.begin().await?;
    if text_channel_ref.host == *local_host {
        queries::read_positions::upsert_local(
            &mut *tx,
            user_ref,
            &start,
            PositionWrite::Advance,
        )
        .await?;
    } else {
        queries::read_positions::upsert_remote(
            &mut *tx,
            user_ref,
            &start,
            PositionWrite::Advance,
        )
        .await?;
    }
    let exists = queries::read_positions::insert_mark(
        &mut *tx,
        local_host,
        user_ref,
        text_channel_ref,
        message,
    )
    .await?;
    if !exists {
        return Err(if located.thread_id.is_some() {
            not_joined()
        } else {
            ApiError::NotFound
        });
    }
    let current = queries::read_positions::get(
        &mut *tx,
        local_host,
        user_ref,
        text_channel_ref,
    )
    .await?
    .ok_or(ApiError::NotFound)?;
    tx.commit().await?;
    // Even if nothing changed, so that a retry tells clients about a mark
    // whose update was lost
    notify(state, user_ref, vec![current.clone()]).await;
    Ok(current)
}

/// The read position at a message, with what owns its text channel, which
/// the message's host gives.
async fn locate(
    state: &AppState,
    session: &Session,
    message_ref: &MessageRef,
) -> ApiResult<OwnedReadPosition> {
    match state.config.locality(&message_ref.host) {
        Locality::Local => {
            queries::read_positions::locate(
                &*state.db_pool,
                &message_ref.host,
                message_ref.id,
            )
            .await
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
            if position.read_position.message.map(|message| message.id)
                != Some(message_ref.id)
            {
                return Err(ApiError::Internal(format!(
                    "{host} located the wrong message"
                )));
            }
            Ok(position)
        }
    }
}

/// Write a home user's read position, on this host or another, as `write`
/// allows, dropping the marks it moves past. Returns the new position,
/// without marks, if it changed.
async fn upsert(
    state: &AppState,
    user_ref: &UserRef,
    position: &OwnedReadPosition,
    write: PositionWrite,
) -> ApiResult<Option<ReadPosition>> {
    let pool = &*state.db_pool;
    let local_host = state.config.public_host();
    let read_position = &position.read_position;
    let moved = if read_position.text_channel_ref.host == *local_host {
        queries::read_positions::upsert_local(pool, user_ref, position, write)
            .await?
    } else {
        queries::read_positions::upsert_remote(pool, user_ref, position, write)
            .await?
    };
    // Joining only starts positions, which have no marks yet
    if moved.is_some() && write != PositionWrite::Join {
        drop_passed_marks(state, user_ref, &read_position.text_channel_ref);
    }
    Ok(moved)
}

/// Drop the marks that a moved position passed, in the background, so that
/// clients hear about the move as soon as it is written. Reads leave out
/// passed marks, so failing to drop them only keeps them longer.
fn drop_passed_marks(
    state: &AppState,
    user_ref: &UserRef,
    text_channel_ref: &TextChannelRef,
) {
    let pool = state.db_pool.clone();
    let local_host = state.config.public_host().clone();
    let user_ref = user_ref.clone();
    let text_channel_ref = text_channel_ref.clone();
    tokio::spawn(async move {
        if let Err(error) = queries::read_positions::delete_passed_marks(
            &*pool,
            &local_host,
            &user_ref,
            &text_channel_ref,
        )
        .await
        {
            log::warn!("Failed to drop passed read marks: {error}");
        }
    });
}

/// A home user's position in the text channel of a located message, with its
/// marks. Fails in a thread they aren't in.
async fn current(
    state: &AppState,
    user_ref: &UserRef,
    located: &OwnedReadPosition,
) -> ApiResult<Option<ReadPosition>> {
    let current = queries::read_positions::get(
        &*state.db_pool,
        state.config.public_host(),
        user_ref,
        &located.read_position.text_channel_ref,
    )
    .await?;
    if current.is_none() && located.thread_id.is_some() {
        return Err(not_joined());
    }
    Ok(current)
}

fn not_joined() -> ApiError {
    ApiError::BadRequest("Join the thread to keep a read position in it".into())
}

/// Write the session user's read position at a message as `write` allows,
/// and tell their clients if it changed. Returns where the position ends up,
/// if it has one, with its marks only if it didn't change.
async fn write(
    state: &AppState,
    session: &Session,
    message_ref: &MessageRef,
    write: PositionWrite,
) -> ApiResult<Option<ReadPosition>> {
    let user_ref = reader(session)?;
    let deletions = state.read_position_order.watch_deletions();
    let located = locate(state, session, message_ref).await?;
    let _writing = state.read_position_order.write(deletions, &located).await?;
    if let Some(moved) = upsert(state, user_ref, &located, write).await? {
        notify(state, user_ref, vec![moved.clone()]).await;
        return Ok(Some(moved));
    }
    let current = current(state, user_ref, &located).await?;
    // A join still in flight when the write looked for a thread position
    // leaves it behind
    let order = |message: Option<MessagePosition>| {
        message.map(|message| (message.created_at, message.id.as_uuid()))
    };
    if write != PositionWrite::Join
        && current.as_ref().is_some_and(|current| {
            order(current.message) < order(located.read_position.message)
        })
    {
        return Err(ApiError::Conflict(
            "The read position changed meanwhile, so try again".into(),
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
        // Seeds are at the latest messages of the text channels a user
        // joins with, so never in threads
        if position.read_position.message.is_none()
            || position.thread_id.is_some()
        {
            return Err(ApiError::Internal(format!(
                "{host} seeded a read position at no message or in a thread"
            )));
        }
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
    for position in &moved {
        drop_passed_marks(state, user_ref, &position.text_channel_ref);
    }
    if !moved.is_empty() {
        notify(state, user_ref, moved).await;
    }
    Ok(())
}

/// Join the session user to a thread at `position`, its latest message, if it
/// has any, and tell their clients. Joining a thread they are in already
/// changes nothing. `deletions` started before asking the thread's host about
/// it.
pub async fn join(
    state: &AppState,
    session: &Session,
    position: &OwnedReadPosition,
    deletions: RemoteDeletions,
) -> ApiResult<()> {
    let user_ref = reader(session)?;
    let host = &position.read_position.text_channel_ref.host;
    if let Locality::Remote(host) = state.config.locality(host) {
        check_owned(host, position)?;
    }
    let _writing = state.read_position_order.write(deletions, position).await?;
    if let Some(position) =
        upsert(state, user_ref, position, PositionWrite::Join).await?
    {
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
    let _removing = state.read_position_order.remove().await;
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
/// matches the channel's kind, at no message or one not so far ahead that
/// later messages could never move it, and without marks.
fn check_owned(host: &Host, position: &OwnedReadPosition) -> ApiResult<()> {
    let read_position = &position.read_position;
    if read_position.text_channel_ref.host != *host
        || !position.is_consistent()
        || !read_position.marks.is_empty()
        || read_position.message.is_some_and(|message| {
            !is_storable(message.created_at)
                || message.created_at
                    > time::OffsetDateTime::now_utc() + MAX_CLOCK_SKEW
        })
    {
        return Err(ApiError::Internal(format!(
            "{host} gave an invalid read position"
        )));
    }
    Ok(())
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

#[cfg(test)]
mod tests {
    use runelink_types::{
        auth::ClientAccessClaims,
        capability::{Capability, preferred_version},
        channel::{
            NewServerChannel, ServerChannelContent, ServerChannelKind,
            ServerChannelRef, TextChannelOwner,
        },
        message::NewMessage,
        server::{
            FullServerMembership, NewServer, Server, ServerId, ServerRole,
        },
        thread::NewServerThread,
        ws::{ClientWsEnvelope, FederationWsUpdate},
    };
    use tokio::{sync::mpsc, task::JoinHandle};

    use super::*;
    use crate::{
        auth::{Authorization, Principal, Requirement, authorize},
        bearer_auth::ClientAuth,
        ops::threads,
        ws::handle_federation_update,
    };

    #[test]
    fn peers_summaries_take_the_threads_this_host_stored() {
        let host = Host::parse("peer.example").unwrap();
        let summary = |thread_id: Option<ServerThreadId>| ReadPositionSummary {
            text_channel_ref: TextChannelRef::new(
                host.clone(),
                TextChannelId::new(),
            ),
            channel_id: Some(ServerChannelId::new()),
            thread_id,
            read_message: None,
            read_marks: Vec::new(),
            latest_message: None,
            unread_count: 0,
        };
        let (parent, joined) = (ServerChannelId::new(), ServerThreadId::new());
        let mut in_thread = summary(Some(ServerThreadId::new()));
        let mut unmarked_thread = summary(None);
        let threads = HashMap::from([
            (in_thread.text_channel_ref.id, (parent, joined)),
            (unmarked_thread.text_channel_ref.id, (parent, joined)),
        ]);
        // Another thread's ID, or none, is replaced with the joined one's.
        for summary in [&mut in_thread, &mut unmarked_thread] {
            assert!(attribute(summary, &threads));
            assert_eq!(summary.channel_id, Some(parent));
            assert_eq!(summary.thread_id, Some(joined));
        }
        // A text channel without a thread position here isn't a thread's.
        assert!(!attribute(&mut summary(Some(joined)), &threads));
        assert!(attribute(&mut summary(None), &threads));
    }

    /// A host with a user connected as a client, and what their client hears
    /// about read positions, threads, and memberships.
    struct Fixture {
        state: AppState,
        session: Session,
        user_ref: UserRef,
        updates: mpsc::UnboundedReceiver<ClientWsEnvelope>,
    }

    impl Fixture {
        /// The host stores what it does, so this names its user uniquely.
        async fn new() -> Self {
            let state = AppState::for_test(
                std::env::var("DATABASE_URL")
                    .expect("Set DATABASE_URL to a migrated test database"),
            )
            .await;
            let user_ref = UserRef::new(
                format!("positions-test-{}", ServerId::new().as_uuid()),
                state.config.public_host().clone(),
            );
            sqlx::query(
                "INSERT INTO users (name, host, role) VALUES ($1, $2, 'user')",
            )
            .bind(&user_ref.name)
            .bind(&user_ref.host)
            .execute(&*state.db_pool)
            .await
            .unwrap();
            let claims = ClientAccessClaims::new(
                &user_ref,
                "test".into(),
                state.config.api_url(),
                "openid".into(),
                time::Duration::minutes(5),
            );
            let session = authorize(
                &state,
                Principal::Client(ClientAuth { claims }),
                Requirement::Client,
            )
            .await
            .unwrap();
            let (sender, updates) = mpsc::unbounded_channel();
            let capabilities = [
                Capability::MembershipsEvents,
                Capability::ReadPositionsEvents,
                Capability::ThreadsEvents,
            ]
            .into_iter()
            .map(|capability| {
                let version = preferred_version(
                    crate::capabilities::client_websocket,
                    &capability,
                );
                (capability, version.unwrap())
            })
            .collect();
            let conn_id = state
                .client_ws_manager
                .register_connection(sender, capabilities)
                .await;
            state
                .client_ws_manager
                .authenticate_connection(conn_id, user_ref.clone())
                .await;
            Self {
                state,
                session,
                user_ref,
                updates,
            }
        }

        fn received(&mut self) -> Vec<ClientWsUpdate> {
            std::iter::from_fn(|| self.updates.try_recv().ok())
                .filter_map(|envelope| match envelope {
                    ClientWsEnvelope::Update { update, .. } => Some(update),
                    _ => None,
                })
                .collect()
        }

        async fn position(
            &self,
            text_channel_ref: &TextChannelRef,
        ) -> Option<ReadPosition> {
            queries::read_positions::get(
                &*self.state.db_pool,
                self.state.config.public_host(),
                &self.user_ref,
                text_channel_ref,
            )
            .await
            .unwrap()
        }

        async fn delete_user(&self) {
            sqlx::query("DELETE FROM users WHERE name = $1 AND host = $2")
                .bind(&self.user_ref.name)
                .bind(&self.user_ref.host)
                .execute(&*self.state.db_pool)
                .await
                .unwrap();
        }
    }

    /// Asserts that `operation` waits, and returns it to finish later.
    async fn waits<T: Send + 'static>(
        operation: impl Future<Output = T> + Send + 'static,
    ) -> JoinHandle<T> {
        let mut operation = tokio::spawn(operation);
        let wait = std::time::Duration::from_millis(200);
        assert!(tokio::time::timeout(wait, &mut operation).await.is_err());
        operation
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn clients_hear_of_positions_before_their_removal() {
        let mut f = Fixture::new().await;
        let (state, session) = (f.state.clone(), f.session.clone());
        let actors = &state.actors;
        let new_server = NewServer {
            title: "positions test".into(),
            description: None,
            default_channels: false,
        };
        let server = actors
            .create_server(
                new_server,
                f.user_ref.clone(),
                Authorization::host(),
            )
            .await
            .unwrap();
        let new_channel = NewServerChannel {
            kind: ServerChannelKind::Text,
            title: "test".into(),
            description: None,
            metadata: None,
            parent_channel_id: None,
        };
        let channel = actors
            .create_channel(server.id, new_channel, Authorization::host())
            .await
            .unwrap();
        let ServerChannelContent::Text { text_channel_id } = channel.content
        else {
            panic!("expected a text channel");
        };
        let new_message = NewMessage {
            author: f.user_ref.clone(),
            body: "test".into(),
            reply_to: None,
            metadata: None,
            idempotency_key: None,
        };
        let send = async |text_channel_id| {
            actors
                .create_message(
                    text_channel_id,
                    new_message.clone(),
                    Authorization::host(),
                )
                .await
                .unwrap()
        };
        let new_thread = NewServerThread {
            starter_message_id: Some(send(text_channel_id).await.id),
            starter_message: None,
            title: None,
            first_message: None,
            metadata: None,
        };
        let thread = threads::create(
            &state,
            &session,
            &ServerChannelRef::new(server.host.clone(), channel.id),
            &new_thread,
        )
        .await
        .unwrap()
        .thread;
        let thread_ref = thread.to_ref();
        let text_channel_ref = thread.text_channel_ref();
        let first = send(thread.text_channel_id).await.to_ref();
        let second = send(thread.text_channel_id).await.to_ref();
        f.received();

        // While something is being removed, no position changes.
        let removing = state.read_position_order.remove().await;
        let setting = waits({
            let (state, session) = (state.clone(), session.clone());
            async move { set(&state, &session, &first).await }
        })
        .await;
        let marking = waits({
            let (state, session) = (state.clone(), session.clone());
            let second = second.clone();
            async move { mark(&state, &session, &second).await }
        })
        .await;
        assert_eq!(f.position(&text_channel_ref).await.unwrap().message, None);
        assert_eq!(f.received(), vec![]);
        drop(removing);
        setting.await.unwrap().unwrap();
        marking.await.unwrap().unwrap();
        assert_eq!(f.received().len(), 2);

        // While a position is written and announced, nobody leaves, and
        // nobody hears that the thread is gone.
        let located = queries::read_positions::locate(
            &*state.db_pool,
            &second.host,
            second.id,
        )
        .await
        .unwrap();
        let write = async || {
            let order = &state.read_position_order;
            order
                .write(order.watch_deletions(), &located)
                .await
                .unwrap()
        };
        let writing = write().await;
        let leaving = waits({
            let (state, session) = (state.clone(), session.clone());
            let thread_ref = thread_ref.clone();
            async move { leave(&state, &session, &thread_ref).await }
        })
        .await;
        assert!(f.position(&text_channel_ref).await.is_some());
        assert_eq!(f.received(), vec![]);
        drop(writing);
        leaving.await.unwrap().unwrap();
        assert_eq!(
            f.received(),
            vec![ClientWsUpdate::ReadPositionsDeleted {
                text_channel_refs: vec![text_channel_ref],
            }]
        );
        let writing = write().await;
        let deleting = waits({
            let actors = actors.clone();
            async move {
                actors
                    .delete_thread(server.id, thread.id, Authorization::host())
                    .await
            }
        })
        .await;
        assert_eq!(f.received(), vec![]);
        drop(writing);
        deleting.await.unwrap().unwrap();
        assert!(matches!(
            f.received().as_slice(),
            [ClientWsUpdate::ThreadDeleted { .. }]
        ));

        actors
            .delete_server(server.id, Authorization::host())
            .await
            .unwrap();
        f.delete_user().await;
    }

    #[tokio::test]
    #[ignore = "requires DATABASE_URL pointing to a migrated PostgreSQL database"]
    async fn positions_dont_start_in_threads_their_host_just_deleted() {
        let mut f = Fixture::new().await;
        let state = f.state.clone();
        let peer = Host::parse("positions-test.example").unwrap();
        let handle = async |update| {
            handle_federation_update(&state, &peer, update)
                .await
                .unwrap();
        };
        let now = crate::db::now();
        let server = Server {
            id: ServerId::new(),
            host: peer.clone(),
            title: "positions test".into(),
            description: None,
            created_at: now,
            updated_at: now,
        };
        let server_ref = server.to_ref();
        let user =
            queries::users::get_by_ref(&*state.db_pool, f.user_ref.clone())
                .await
                .unwrap();
        handle(FederationWsUpdate::MembershipUpserted(
            FullServerMembership {
                server,
                user,
                role: ServerRole::Member,
                joined_at: now,
                updated_at: now,
                synced_at: None,
            },
        ))
        .await;
        f.received();

        let position = || OwnedReadPosition {
            owner: TextChannelOwner::Server(server_ref.id),
            channel_id: Some(ServerChannelId::new()),
            thread_id: Some(ServerThreadId::new()),
            read_position: ReadPosition::new(
                TextChannelRef::new(peer.clone(), TextChannelId::new()),
                None,
            ),
        };
        // The peer describes the threads, and then the updates that delete
        // the first and the channel of the second are handled before their
        // joins continue. The third is in another channel.
        let [deleted, in_deleted_channel, other] =
            [position(), position(), position()];
        let [first, second, third] =
            [(); 3].map(|()| state.read_position_order.watch_deletions());
        handle(FederationWsUpdate::ThreadDeleted {
            server_ref: server_ref.clone(),
            channel_id: deleted.channel_id.unwrap(),
            thread_id: deleted.thread_id.unwrap(),
            text_channel_id: deleted.read_position.text_channel_ref.id,
        })
        .await;
        handle(FederationWsUpdate::ChannelDeleted {
            server_ref: server_ref.clone(),
            channel_id: in_deleted_channel.channel_id.unwrap(),
        })
        .await;
        f.received();
        for (position, deletions) in
            [(&deleted, first), (&in_deleted_channel, second)]
        {
            let joined = join(&state, &f.session, position, deletions).await;
            assert!(matches!(joined, Err(ApiError::NotFound)), "{joined:?}");
            let text_channel_ref = &position.read_position.text_channel_ref;
            assert_eq!(f.position(text_channel_ref).await, None);
        }
        assert_eq!(f.received(), vec![]);
        join(&state, &f.session, &other, third).await.unwrap();
        assert_eq!(
            f.received(),
            vec![ClientWsUpdate::ReadPositionsUpdated(vec![
                other.read_position.clone()
            ])]
        );

        // Its deletion still drops a position that started before it.
        handle(FederationWsUpdate::ThreadDeleted {
            server_ref: server_ref.clone(),
            channel_id: other.channel_id.unwrap(),
            thread_id: other.thread_id.unwrap(),
            text_channel_id: other.read_position.text_channel_ref.id,
        })
        .await;
        let text_channel_ref = &other.read_position.text_channel_ref;
        assert_eq!(f.position(text_channel_ref).await, None);

        handle(FederationWsUpdate::ServerDeleted { server_ref }).await;
        f.delete_user().await;
    }
}
