//! The channel actor: the messages of one text channel.

use std::{collections::HashMap, ops::Deref, sync::Arc};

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
    SharedState, Update, begin_checked, check_auth, message_upserted,
    thread_upserted,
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

/// The most messages sent at once. The owner's state stays locked meanwhile,
/// which holds up its actor.
const MAX_BATCH: usize = 64;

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
        // An operation taken from the inbox but not run yet
        let mut next = None;
        loop {
            let envelope = match next.take() {
                Some(envelope) => Some(envelope),
                None => inbox.recv().await,
            };
            let Some(envelope) = envelope else {
                break;
            };
            // Held until the message is fanned out, so that owner operations
            // never interleave with it.
            let mut state = Guard::Read(shared.read().await);
            // A message that reopens its archived thread runs alone, as an
            // owner operation does, so that nothing changes the thread, such
            // as its starter message, before clients hear about it.
            let creates = matches!(envelope.op, ChannelOp::Create(_));
            let reopens = creates
                && state.archived_text_channels.contains(&text_channel_id);
            let Envelope { op, auth, reply } = envelope;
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
            // Along with the messages queued behind it already, without
            // waiting for more
            let mut batch = Vec::new();
            let is_forum = state.forum_text_channels.contains(&text_channel_id);
            while creates
                && !reopens
                && !is_forum
                && batch.len() < MAX_BATCH - 1
            {
                match inbox.try_recv() {
                    Ok(envelope)
                        if matches!(envelope.op, ChannelOp::Create(_)) =>
                    {
                        batch.push(envelope);
                    }
                    envelope => {
                        next = envelope.ok();
                        break;
                    }
                }
            }
            if !batch.is_empty() {
                batch.insert(0, Envelope { op, auth, reply });
                send_all(
                    &ctx,
                    owner,
                    text_channel_id,
                    &state,
                    &mut clock,
                    batch,
                )
                .await;
                continue;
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

/// Send messages that were queued together with one statement, telling
/// clients before the senders. Any it doesn't insert are then sent alone, which
/// finds out why.
async fn send_all(
    ctx: &ActorCtx,
    owner: TextChannelOwner,
    text_channel_id: TextChannelId,
    state: &OwnerState,
    clock: &mut Clock,
    batch: Vec<Envelope<ChannelOp, Message>>,
) {
    let batch = batch
        .into_iter()
        .map(|envelope| (MessageId::new(), envelope))
        .collect::<Vec<_>>();
    let inserted =
        insert_all(ctx, owner, text_channel_id, state, clock, &batch).await;
    let mut inserted = match inserted {
        Ok(inserted) => inserted,
        // The database refused one, such as because its author was just
        // deleted, so it inserted none
        Err(
            ApiError::DatabaseError(_)
            | ApiError::ForeignKeyViolation
            | ApiError::UniqueViolation,
        ) => HashMap::new(),
        // They may have been inserted, so trying again could send them twice
        Err(error) => {
            let error = error.to_string();
            for (_, Envelope { reply, .. }) in batch {
                let _ = reply.send(Err(ApiError::Unknown(error.clone())));
            }
            return;
        }
    };
    let mut updates = Vec::new();
    let mut sent = Vec::new();
    let mut rest = Vec::new();
    for (id, envelope) in batch {
        if let Some(message) = inserted.remove(&id) {
            updates.push(message_upserted(owner, message.clone()));
            sent.push((envelope.reply, message));
        } else {
            rest.push(envelope);
        }
    }
    let targets = state.targets(&ctx.config);
    ctx.fanout(&targets, updates).await;
    for (reply, message) in sent {
        let _ = reply.send(Ok(message));
    }
    for Envelope { op, auth, reply } in rest {
        let result =
            execute(ctx, owner, text_channel_id, state, clock, op, auth).await;
        let result = match result {
            Ok((message, updates)) => {
                ctx.fanout(&targets, updates).await;
                Ok(message)
            }
            Err(error) => Err(error),
        };
        let _ = reply.send(result);
    }
}

/// Insert the messages of a batch that are allowed, with the given IDs.
async fn insert_all(
    ctx: &ActorCtx,
    owner: TextChannelOwner,
    text_channel_id: TextChannelId,
    state: &OwnerState,
    clock: &mut Clock,
    batch: &[(MessageId, Envelope<ChannelOp, Message>)],
) -> ApiResult<HashMap<MessageId, Message>> {
    let mut conn = ctx.db_pool.acquire().await?;
    let mut new_messages = Vec::new();
    for (id, Envelope { op, auth, .. }) in batch {
        if let ChannelOp::Create(new_message) = op
            && check_auth(ctx, owner, state, auth, &mut conn).await.is_ok()
        {
            let now = clock.next(&mut conn, text_channel_id).await?;
            new_messages.push((*id, now, new_message));
        }
    }
    let host = ctx.config.public_host();
    queries::messages::insert_all(
        &mut conn,
        host,
        text_channel_id,
        &new_messages,
    )
    .await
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
    if matches!(op, ChannelOp::Create(_)) && !reopens {
        let mut conn = ctx.db_pool.acquire().await?;
        check_auth(ctx, owner, state, &auth, &mut conn).await?;
        if is_forum {
            return Err(ApiError::BadRequest(
                "Messages can't be sent in a forum, so start a post instead"
                    .into(),
            ));
        }
        let now = clock.next(&mut conn, text_channel_id).await?;
        let message = apply(&mut conn, host, text_channel_id, op, now).await?;
        let update = message_upserted(owner, message.clone());
        return Ok((message, vec![update]));
    }
    let mut tx = begin_checked(ctx, owner, state, &auth).await?;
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
    // The server actor also writes the messages of forums
    if is_forum {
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
