use runelink_types::{
    message::MessageRef,
    reaction::{
        MessageReactions, ReactionChange, ReactionUsersPage, ReactionUsersQuery,
    },
    ws::{FederationWsReply, FederationWsRequest},
};

use super::{
    federation,
    messages::{MessageTarget, page_limit},
};
use crate::{
    auth::Session,
    config::Locality,
    error::{ApiError, ApiResult},
    queries,
    state::AppState,
};

/// The most users a page holds.
const MAX_PAGE_LIMIT: u32 = 100;

/// An emoji as it is stored. Some have several spellings, of which this gives
/// one.
fn parse_emoji(emoji: &str) -> ApiResult<&'static str> {
    emojis::get(emoji)
        .map(emojis::Emoji::as_str)
        .ok_or_else(|| {
            ApiError::BadRequest("A reaction must be one emoji".into())
        })
}

/// Add or remove the session user's reaction to a message.
pub async fn set(
    state: &AppState,
    session: &Session,
    target: MessageTarget<'_>,
    emoji: String,
    reacted: bool,
) -> ApiResult<MessageReactions> {
    match target {
        MessageTarget::Local(location) => {
            let change = ReactionChange {
                user_ref: session.require_user_ref()?.clone(),
                emoji: parse_emoji(&emoji)?.into(),
                reacted,
            };
            state
                .actors
                .set_reaction(
                    location.text_channel_id,
                    location.message_id,
                    change,
                    session.authorization(),
                )
                .await
        }
        MessageTarget::Remote(message_ref) => federation::request!(
            state,
            &message_ref.host,
            Some(session),
            FederationWsRequest::ReactionsSet {
                message_id: message_ref.id,
                emoji,
                reacted,
            },
            FederationWsReply::ReactionsSet(reactions) => reactions
        ),
    }
}

/// Get a page of the users who reacted to a message with an emoji. Whoever can
/// read the message can.
pub async fn get_users(
    state: &AppState,
    session: &Session,
    message_ref: &MessageRef,
    emoji: String,
    page: ReactionUsersQuery,
) -> ApiResult<ReactionUsersPage> {
    match state.config.locality(&message_ref.host) {
        Locality::Local => {
            let limit = page_limit(page.limit, MAX_PAGE_LIMIT)?;
            queries::reactions::get_users(
                &*state.db_pool,
                message_ref.id,
                parse_emoji(&emoji)?,
                page.after.as_ref(),
                limit,
            )
            .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ReactionsGetUsers {
                message_id: message_ref.id,
                emoji,
                page,
            },
            FederationWsReply::ReactionsGetUsers(page) => page
        ),
    }
}

/// Auth requirements for reactions.
pub mod auth {
    use super::*;
    use crate::{
        auth::Requirement as Req, ops::messages::auth::owner_member,
        queries::messages::MessageLocation,
    };

    /// Members of the message's server or DM channel. A remote message's host
    /// checks this.
    pub fn set(target: &MessageTarget) -> Req {
        match target {
            MessageTarget::Local(location) => {
                owner_member(&location.host, location.owner).client_only()
            }
            MessageTarget::Remote(_) => Req::Client,
        }
    }

    pub mod federated {
        use super::*;

        pub fn set(location: &MessageLocation) -> Req {
            owner_member(&location.host, location.owner).federated_only()
        }
    }
}
