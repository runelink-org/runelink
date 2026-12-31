use runelink_types::{
    reaction::{MessageReactions, ReactionChange},
    ws::{FederationWsReply, FederationWsRequest},
};

use super::{federation, messages::MessageTarget};
use crate::{
    auth::Session,
    error::{ApiError, ApiResult},
    state::AppState,
};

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
            // Some emoji have several spellings, of which this gives one
            let emoji = emojis::get(&emoji).ok_or_else(|| {
                ApiError::BadRequest("A reaction must be one emoji".into())
            })?;
            let change = ReactionChange {
                user_ref: session.require_user_ref()?.clone(),
                emoji: emoji.as_str().into(),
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
