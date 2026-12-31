//! Reactions to the messages of a channel actor, which sends the changes to
//! them in batches.

use std::{collections::HashMap, future, time::Duration};

use runelink_types::{
    channel::{TextChannelId, TextChannelOwner, TextChannelRef},
    message::MessageId,
    reaction::{
        MessageReactions, MessageReactionsUpdate, OwnedReactionsUpdate,
        ReactionChange, ReactionsUpdate,
    },
    ws::{ClientWsUpdate, FederationWsUpdate},
};
use time::OffsetDateTime;
use tokio::time::{Instant, sleep_until};

use super::{ActorCtx, OwnerState, Update, begin_checked};
use crate::{auth::Authorization, error::ApiResult, queries};

/// How often a text channel's changed reactions are sent at most. The first
/// change after a pause is sent at once.
const SEND_INTERVAL: Duration = Duration::from_millis(500);

/// Changes to reactions that no one was told of yet, by message, with the
/// latest one of each user and emoji.
#[derive(Default)]
pub(super) struct ChangedReactions {
    messages: HashMap<MessageId, Vec<ReactionChange>>,
    /// When to send them, if there are any.
    due_at: Option<Instant>,
    sent_at: Option<Instant>,
}

impl ChangedReactions {
    pub fn add(&mut self, message_id: MessageId, change: ReactionChange) {
        let changes = self.messages.entry(message_id).or_default();
        changes.retain(|earlier| {
            earlier.user_ref != change.user_ref || earlier.emoji != change.emoji
        });
        changes.push(change);
        let now = Instant::now();
        self.due_at.get_or_insert(match self.sent_at {
            Some(sent_at) => now.max(sent_at + SEND_INTERVAL),
            None => now,
        });
    }

    /// Waits until there are changes to send.
    pub async fn due(&self) {
        match self.due_at {
            Some(due_at) => sleep_until(due_at).await,
            None => future::pending().await,
        }
    }

    /// Sends the current reactions to the messages that changed.
    pub async fn send(
        &mut self,
        ctx: &ActorCtx,
        owner: TextChannelOwner,
        text_channel_id: TextChannelId,
        state: &OwnerState,
    ) {
        let mut reactions = match self.load(ctx).await {
            Ok(reactions) => reactions,
            Err(error) => {
                log::warn!("Changed reactions are sent later: {error}");
                self.due_at = Some(Instant::now() + SEND_INTERVAL);
                return;
            }
        };
        self.due_at = None;
        self.sent_at = Some(Instant::now());
        // Messages that were deleted since have none
        let messages: Vec<_> = self
            .messages
            .drain()
            .filter_map(|(message_id, changes)| {
                Some(MessageReactionsUpdate {
                    message_id,
                    reactions: reactions.remove(&message_id)?,
                    changes,
                })
            })
            .collect();
        if messages.is_empty() {
            return;
        }
        let update = ReactionsUpdate {
            text_channel_ref: TextChannelRef::new(
                ctx.config.public_host().clone(),
                text_channel_id,
            ),
            messages,
        };
        let update = Update {
            client: ClientWsUpdate::ReactionsUpdated(update.clone()),
            federation: FederationWsUpdate::ReactionsUpdated(
                OwnedReactionsUpdate { owner, update },
            ),
        };
        ctx.fanout(&state.targets(&ctx.config), vec![update]).await;
    }

    async fn load(
        &self,
        ctx: &ActorCtx,
    ) -> ApiResult<HashMap<MessageId, MessageReactions>> {
        let ids: Vec<_> = self.messages.keys().map(|id| id.as_uuid()).collect();
        let mut conn = ctx.db_pool.acquire().await?;
        queries::reactions::get(&mut conn, &ids, None).await
    }
}

/// Add or remove a user's reaction. Returns the message's reactions, and
/// whether they changed.
pub(super) async fn set(
    ctx: &ActorCtx,
    owner: TextChannelOwner,
    text_channel_id: TextChannelId,
    state: &OwnerState,
    auth: &Authorization,
    message_id: MessageId,
    change: &ReactionChange,
) -> ApiResult<(MessageReactions, bool)> {
    let mut tx = begin_checked(ctx, owner, state, auth).await?;
    let now = crate::db::now();
    let changed = queries::reactions::set(
        &mut tx,
        text_channel_id,
        message_id,
        change,
        now,
    )
    .await?;
    let ids = [message_id.as_uuid()];
    let reactions =
        queries::reactions::get(&mut tx, &ids, Some(&change.user_ref))
            .await?
            .remove(&message_id)
            // Removing one from a message that never had any
            .unwrap_or(MessageReactions {
                counts: Vec::new(),
                own: Vec::new(),
                updated_at: OffsetDateTime::UNIX_EPOCH,
            });
    tx.commit().await?;
    Ok((reactions, changed))
}
