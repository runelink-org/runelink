//! The channel actor: the messages of one text channel and the reactions to
//! them.

use std::{ops::Deref, sync::Arc};

use runelink_types::{
    channel::{TextChannelId, TextChannelOwner},
    host::Host,
    message::{Message, MessageContent, MessageId, MessageUpdate, NewMessage},
    reaction::{MessageReactions, ReactionChange},
};
use sqlx::PgConnection;
use time::{Duration, OffsetDateTime};
use tokio::sync::{Mutex, RwLockReadGuard, RwLockWriteGuard, mpsc};

use super::{
    ActorCtx, ChannelMailbox, Envelope, MAILBOX_CAPACITY, OwnerState, Registry,
    SharedState, Update, begin_checked, check_auth, check_displayed,
    message_upserted,
    reactions::{self, ChangedReactions},
    thread_upserted,
};
use crate::{
    auth::Authorization,
    error::{ApiError, ApiResult},
    queries,
};

#[derive(Debug)]
pub(super) enum ChannelOp {
    Message(MessageOp),
    SetReaction {
        message_id: MessageId,
        change: ReactionChange,
    },
}

#[derive(Debug)]
pub(super) enum MessageOp {
    Create(NewMessage),
    Update {
        message_id: MessageId,
        update: MessageUpdate,
    },
    Delete(MessageId),
}

#[derive(Debug)]
#[expect(clippy::large_enum_variant, reason = "almost all are messages")]
pub(super) enum ChannelOutput {
    Message(Message),
    Reactions(MessageReactions),
}

pub(super) fn spawn(
    ctx: ActorCtx,
    registry: Arc<Mutex<Registry>>,
    owner: TextChannelOwner,
    text_channel_id: TextChannelId,
    shared: SharedState,
) -> ChannelMailbox {
    let (mailbox, mut inbox) =
        mpsc::channel::<Envelope<ChannelOp, ChannelOutput>>(MAILBOX_CAPACITY);
    tokio::spawn(async move {
        let mut clock = Clock::default();
        let mut changed_reactions = ChangedReactions::default();
        loop {
            let envelope = tokio::select! {
                envelope = inbox.recv() => envelope,
                () = changed_reactions.due() => {
                    let state = shared.read().await;
                    // If the channel is gone, or its owner's actor panicked,
                    // the members can't be trusted. Clients still load the
                    // reactions with the messages.
                    if state.text_channels.contains(&text_channel_id) {
                        changed_reactions
                            .send(&ctx, owner, text_channel_id, &state)
                            .await;
                    } else {
                        changed_reactions = ChangedReactions::default();
                    }
                    continue;
                }
            };
            let Some(Envelope { op, auth, reply }) = envelope else {
                break;
            };
            // Held until the message is fanned out, so that owner operations
            // never interleave with it.
            let mut state = Guard::Read(shared.read().await);
            // A message that reopens its archived thread runs alone, as an
            // owner operation does, so that nothing changes the thread, such
            // as its starter message, before clients hear about it.
            let reopens =
                matches!(op, ChannelOp::Message(MessageOp::Create(_)))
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
                let _ = reply.send(Err(ApiError::ActorStopped));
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
                    let _ = reply.send(Err(ApiError::ActorStopped));
                }
                break;
            }
            let op = match op {
                ChannelOp::Message(op) => op,
                ChannelOp::SetReaction { message_id, change } => {
                    let result = reactions::set(
                        &ctx,
                        owner,
                        text_channel_id,
                        &state,
                        &auth,
                        message_id,
                        &change,
                    )
                    .await;
                    let _ = reply.send(result.map(|(reactions, changed)| {
                        if changed {
                            changed_reactions.add(message_id, change);
                        }
                        ChannelOutput::Reactions(reactions)
                    }));
                    continue;
                }
            };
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
                    Ok(ChannelOutput::Message(message))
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
    op: MessageOp,
    auth: Authorization,
) -> ApiResult<(Message, Vec<Update>)> {
    let host = ctx.config.public_host();
    let is_forum = state.forum_text_channels.contains(&text_channel_id);
    let reopens = matches!(op, MessageOp::Create(_))
        && state.archived_text_channels.contains(&text_channel_id);
    // The most common operation, with a single write, needs no transaction
    let is_single_write = matches!(
        &op,
        MessageOp::Create(message) if message.attachments.is_empty()
    );
    if is_single_write && !reopens && !is_forum {
        let mut conn = ctx.db_pool.acquire().await?;
        check_auth(ctx, owner, state, &auth, &mut conn).await?;
        if let MessageOp::Create(message) = &op {
            check_displayed(&mut conn, owner, state, message).await?;
        }
        let now = clock.next(&mut conn, text_channel_id).await?;
        let message = apply(&mut conn, host, text_channel_id, op, now).await?;
        let update = message_upserted(owner, message.clone());
        return Ok((message, vec![update]));
    }
    let mut tx = begin_checked(ctx, owner, state, &auth).await?;
    if let MessageOp::Create(message) = &op {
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
        if matches!(op, MessageOp::Create(_)) {
            return Err(ApiError::BadRequest(
                "Messages can't be sent in a forum, so start a post instead"
                    .into(),
            ));
        }
        // The server actor also writes the messages of forums
        clock.last = None;
    }
    let now = clock.next(&mut tx, text_channel_id).await?;
    let is_delete = matches!(op, MessageOp::Delete(_));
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
    op: MessageOp,
    now: OffsetDateTime,
) -> ApiResult<Message> {
    match op {
        MessageOp::Create(new_message) => {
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
        MessageOp::Update { message_id, update } => {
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
        MessageOp::Delete(message_id) => {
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
