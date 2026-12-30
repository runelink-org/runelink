//! The channel actor: the messages of one text channel.

use std::{ops::Deref, sync::Arc};

use runelink_types::{
    channel::{TextChannelId, TextChannelOwner},
    host::Host,
    message::{Message, MessageContent, MessageId, MessageUpdate, NewMessage},
};
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
use tokio::sync::{Mutex, RwLockReadGuard, RwLockWriteGuard, mpsc};

use super::{
    ActorCtx, ChannelMailbox, Envelope, MAILBOX_CAPACITY, OwnerState, Registry,
    SharedState, Update, begin_checked, check_auth, check_displayed,
    message_upserted, thread_upserted,
};
use crate::{
    auth::Authorization,
    error::{ApiError, ApiResult},
    queries,
};

#[derive(Debug)]
pub(super) enum ChannelOp {
    Create(NewMessage),
    Update {
        message_id: MessageId,
        update: MessageUpdate,
    },
    Delete(MessageId),
}

pub(super) fn spawn(
    ctx: ActorCtx,
    registry: Arc<Mutex<Registry>>,
    owner: TextChannelOwner,
    text_channel_id: TextChannelId,
    shared: SharedState,
) -> ChannelMailbox {
    let (mailbox, mut inbox) =
        mpsc::channel::<Envelope<ChannelOp, Message>>(MAILBOX_CAPACITY);
    tokio::spawn(async move {
        let mut clock = Clock::default();
        while let Some(Envelope { op, auth, reply }) = inbox.recv().await {
            // Held until the message is fanned out, so that owner operations
            // never interleave with it.
            let mut state = Guard::Read(shared.read().await);
            // A message that reopens its archived thread runs alone, as an
            // owner operation does, so that nothing changes the thread, such
            // as its starter message, before clients hear about it.
            let reopens = matches!(op, ChannelOp::Create(_))
                && state.archived_text_channels.contains(&text_channel_id);
            if reopens {
                // Refused before taking the write lock, which holds up the
                // owner's other channels
                let checked = async {
                    let mut conn = ctx.db_pool.acquire().await?;
                    check_auth(&ctx, owner, &state, &auth, &mut conn).await
                };
                if let Err(error) = checked.await {
                    let _ = reply.send(Err(error));
                    continue;
                }
                drop(state);
                state = Guard::Write(shared.write().await);
            }
            if !state.text_channels.contains(&text_channel_id) {
                let _ = reply.send(Err(ApiError::NotFound));
                drop(state);
                // The channel is gone, or its owner's actor panicked and a
                // reload can restore it. Either way, this actor refuses what
                // it has queued without checking the state again, and stops.
                // It leaves the registry here if its owner's actor didn't
                // clear it.
                inbox.close();
                let mut registry = registry.lock().await;
                if registry
                    .channels
                    .get(&text_channel_id)
                    .is_some_and(|mailbox| mailbox.is_closed())
                {
                    registry.channels.remove(&text_channel_id);
                }
                drop(registry);
                while let Some(Envelope { reply, .. }) = inbox.recv().await {
                    let _ = reply.send(Err(ApiError::NotFound));
                }
                break;
            }
            let result = execute(
                &ctx,
                owner,
                text_channel_id,
                &state,
                &mut clock,
                op,
                auth,
            )
            .await;
            let result = match result {
                Ok((message, updates)) => {
                    // If this isn't reached after a commit, the entry only
                    // costs a later message the write lock, since reopening
                    // checks the database.
                    if let Guard::Write(state) = &mut state {
                        state.archived_text_channels.remove(&text_channel_id);
                    }
                    if !updates.is_empty() {
                        ctx.fanout(&state.targets(&ctx.config), updates).await;
                    }
                    Ok(message)
                }
                Err(error) => Err(error),
            };
            let _ = reply.send(result);
        }
    });
    mailbox
}

/// The channel actor's hold on its owner's state: the read side, or the write
/// side for a message that reopens its thread.
enum Guard<'a> {
    Read(RwLockReadGuard<'a, OwnerState>),
    Write(RwLockWriteGuard<'a, OwnerState>),
}

impl Deref for Guard<'_> {
    type Target = OwnerState;

    fn deref(&self) -> &OwnerState {
        match self {
            Self::Read(guard) => guard,
            Self::Write(guard) => guard,
        }
    }
}

/// Run one operation, returning the message and the updates that tell clients
/// what changed.
async fn execute(
    ctx: &ActorCtx,
    owner: TextChannelOwner,
    text_channel_id: TextChannelId,
    state: &OwnerState,
    clock: &mut Clock,
    op: ChannelOp,
    auth: Authorization,
) -> ApiResult<(Message, Vec<Update>)> {
    let host = ctx.config.public_host();
    let is_forum = state.forum_text_channels.contains(&text_channel_id);
    let reopens = matches!(op, ChannelOp::Create(_))
        && state.archived_text_channels.contains(&text_channel_id);
    // The most common operation, with a single write, needs no transaction
    let is_single_write = matches!(
        &op,
        ChannelOp::Create(message) if message.attachments.is_empty()
    );
    if is_single_write && !reopens && !is_forum {
        let mut conn = ctx.db_pool.acquire().await?;
        check_auth(ctx, owner, state, &auth, &mut conn).await?;
        if let ChannelOp::Create(message) = &op {
            check_displayed(&mut conn, owner, state, message).await?;
        }
        let now = clock.next(&mut conn, text_channel_id).await?;
        let message = apply(&mut conn, host, text_channel_id, op, now).await?;
        let update = message_upserted(owner, message.clone());
        return Ok((message, vec![update]));
    }
    let mut tx = begin_checked(ctx, owner, state, &auth).await?;
    if let ChannelOp::Create(message) = &op {
        check_displayed(&mut tx, owner, state, message).await?;
    }
    let mut updates = Vec::new();
    // A new message reopens its archived thread, which clients hear about
    // first.
    if reopens
        && let Some(thread_id) =
            queries::threads::reopen(&mut *tx, text_channel_id).await?
    {
        let thread =
            queries::threads::get_by_id(&mut *tx, host, thread_id).await?;
        updates.push(thread_upserted(thread));
    }
    if is_forum {
        if matches!(op, ChannelOp::Create(_)) {
            return Err(ApiError::BadRequest(
                "Messages can't be sent in a forum, so start a post instead"
                    .into(),
            ));
        }
        // The server actor also writes the messages of forums
        clock.last = None;
    }
    let now = clock.next(&mut tx, text_channel_id).await?;
    let is_delete = matches!(op, ChannelOp::Delete(_));
    let mut message = apply(&mut tx, host, text_channel_id, op, now).await?;
    tx.commit().await?;
    // Deleting again keeps the first deletion, which clients have, so they
    // don't count it twice
    let changed = !is_delete
        || matches!(
            message.content,
            MessageContent::Deleted { deleted_at, .. } if deleted_at == now
        );
    if changed {
        updates.push(message_upserted(owner, message.clone()));
    }
    // Authors can delete their messages after leaving, but must not see what
    // others wrote since
    if !auth
        .user_ref()
        .is_some_and(|user| state.members.contains_key(user))
    {
        message.reply_preview = None;
    }
    Ok((message, updates))
}

async fn apply(
    conn: &mut PgConnection,
    host: &Host,
    text_channel_id: TextChannelId,
    op: ChannelOp,
    now: OffsetDateTime,
) -> ApiResult<Message> {
    match op {
        ChannelOp::Create(new_message) => {
            if let Some(reply_to) = new_message.reply_to {
                check_reply_target(conn, host, text_channel_id, reply_to)
                    .await?;
            }
            // The actor, not the database, assigns IDs and times.
            let message_id = MessageId::new();
            queries::messages::insert(
                conn,
                host,
                message_id,
                text_channel_id,
                &new_message,
                now,
            )
            .await
        }
        ChannelOp::Update { message_id, update } => {
            queries::messages::update(
                conn,
                host,
                text_channel_id,
                message_id,
                &update,
                now,
            )
            .await
        }
        ChannelOp::Delete(message_id) => {
            queries::messages::delete(
                conn,
                host,
                text_channel_id,
                message_id,
                now,
            )
            .await
        }
    }
}

/// Deleted targets remain valid. Channel restrictions belong here, rather than
/// in the schema, to allow broader scopes in the future.
async fn check_reply_target(
    conn: &mut PgConnection,
    host: &Host,
    text_channel_id: TextChannelId,
    reply_to: MessageId,
) -> ApiResult<()> {
    let not_found = || {
        ApiError::BadRequest(
            "Reply target not found in this text channel".into(),
        )
    };
    let target = queries::messages::get_by_id(conn, host, reply_to)
        .await
        .map_err(|error| match error {
            ApiError::NotFound => not_found(),
            error => error,
        })?;
    if target.text_channel_id != text_channel_id {
        return Err(not_found());
    }
    Ok(())
}

/// Message times, which the actor chooses so that they only move forward
/// within the channel, even if the system clock steps back.
#[derive(Default)]
struct Clock {
    last: Option<OffsetDateTime>,
}

impl Clock {
    /// A time later than any already stored on the channel's messages, which
    /// the actor remembers instead of reading again.
    async fn next(
        &mut self,
        conn: &mut PgConnection,
        text_channel_id: TextChannelId,
    ) -> ApiResult<OffsetDateTime> {
        let next = next_time(conn, text_channel_id, self.last).await?;
        self.last = Some(next);
        Ok(next)
    }
}

/// A time later than any already stored on a text channel's messages, or
/// than `last`, if the caller knows the latest, at the database's
/// microsecond precision so that the caller knows the stored value without
/// reading it back.
pub(super) async fn next_time(
    conn: &mut PgConnection,
    text_channel_id: TextChannelId,
    last: Option<OffsetDateTime>,
) -> ApiResult<OffsetDateTime> {
    let last = match last {
        Some(last) => Some(last),
        None => queries::messages::latest_time(conn, text_channel_id).await?,
    };
    let now = crate::db::now();
    Ok(match last {
        Some(last) => now.max(last + Duration::microseconds(1)),
        None => now,
    })
}
