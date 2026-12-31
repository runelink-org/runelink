use runelink_types::{
    channel::{TextChannelId, TextChannelOwner, TextChannelRef},
    dm_channel::DmChannelRef,
    host::Host,
    message::{
        Message, MessageId, MessagePage, MessagePageCursor, MessagePageQuery,
        MessageRef, NewMessage,
    },
    server::ServerRef,
    user::UserRef,
    ws::{FederationWsReply, FederationWsRequest},
};
use sqlx::PgConnection;

use super::federation;
use crate::{
    auth::{Requirement, Session},
    config::Locality,
    db,
    error::{ApiError, ApiResult},
    queries::{self, messages::MessageLocation},
    state::AppState,
};

/// Create a new message in a channel.
pub async fn create(
    state: &AppState,
    session: &Session,
    text_channel_ref: &TextChannelRef,
    new_message: &NewMessage,
) -> ApiResult<Message> {
    match state.config.locality(&text_channel_ref.host) {
        Locality::Local => {
            let author = Requirement::Poster(new_message.author.clone());
            state
                .actors
                .create_message(
                    text_channel_ref.id,
                    new_message.clone(),
                    session.authorization().and(author),
                )
                .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::MessagesCreate {
                text_channel_id: text_channel_ref.id,
                new_message: new_message.clone(),
            },
            FederationWsReply::MessagesCreate(message) => message
        ),
    }
}

/// The size of message pages that don't give a limit, unless this host's
/// maximum is lower.
const DEFAULT_MESSAGE_PAGE_LIMIT: u32 = 50;

/// The size of a message page with the `requested` limit on a host with the
/// `max` limit, which lowers larger limits.
fn message_page_limit(requested: Option<u32>, max: u32) -> ApiResult<u32> {
    match requested.unwrap_or(DEFAULT_MESSAGE_PAGE_LIMIT).min(max) {
        0 => Err(ApiError::BadRequest(
            "The message page limit must be at least 1".into(),
        )),
        limit => Ok(limit),
    }
}

/// Get a page of messages in a text channel.
pub async fn get_by_text_channel(
    state: &AppState,
    session: &Session,
    text_channel_ref: &TextChannelRef,
    page: MessagePageQuery,
) -> ApiResult<MessagePage> {
    match state.config.locality(&text_channel_ref.host) {
        Locality::Local => {
            let limit = message_page_limit(
                page.limit,
                state.config.max_message_page_limit,
            )?;
            // Both sides of an `around` page are read in one snapshot, so
            // that they agree. Other pages read one side, and at most check
            // whether the other has any messages.
            let (mut tx, mut pooled);
            let conn: &mut PgConnection =
                if let Some(MessagePageCursor::Around(_)) = page.cursor {
                    tx = db::begin_snapshot(&state.db_pool).await?;
                    &mut tx
                } else {
                    pooled = state.db_pool.acquire().await?;
                    &mut pooled
                };
            let mut page = queries::messages::get_by_text_channel(
                &mut *conn,
                state.config.public_host(),
                text_channel_ref.id,
                page.cursor,
                limit,
            )
            .await?;
            queries::reactions::fill(
                conn,
                session.user_ref.as_ref(),
                &mut page.messages,
            )
            .await?;
            Ok(page)
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::MessagesGetByTextChannel {
                text_channel_id: text_channel_ref.id,
                page,
            },
            FederationWsReply::MessagesGetByTextChannel(page) => page
        ),
    }
}

/// Get a message by its ID.
pub async fn get_by_id(
    state: &AppState,
    session: &Session,
    message_ref: &MessageRef,
) -> ApiResult<Message> {
    match state.config.locality(&message_ref.host) {
        Locality::Local => {
            let mut conn = state.db_pool.acquire().await?;
            let mut message = queries::messages::get_by_id(
                &mut *conn,
                state.config.public_host(),
                message_ref.id,
            )
            .await?;
            queries::reactions::fill(
                &mut conn,
                session.user_ref.as_ref(),
                std::slice::from_mut(&mut message),
            )
            .await?;
            Ok(message)
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::MessagesGetById {
                message_id: message_ref.id,
            },
            FederationWsReply::MessagesGetById(message) => message
        ),
    }
}

/// Where an edit or delete of a message goes.
#[derive(Debug)]
pub enum MessageTarget<'a> {
    /// A message on this host.
    Local(MessageLocation),
    /// A message on another host, which authorizes the request itself.
    Remote(&'a MessageRef),
}

/// Find where an edit or delete goes. A local message's location serves both
/// its permission check and its routing, so it is looked up once.
pub async fn locate<'a>(
    state: &AppState,
    message_ref: &'a MessageRef,
) -> ApiResult<MessageTarget<'a>> {
    Ok(match state.config.locality(&message_ref.host) {
        Locality::Local => MessageTarget::Local(
            queries::messages::get_location(
                &state.db_pool,
                state.config.public_host(),
                message_ref.id,
            )
            .await?,
        ),
        Locality::Remote(_) => MessageTarget::Remote(message_ref),
    })
}

/// Delete a message by ID.
pub async fn delete(
    state: &AppState,
    session: &Session,
    target: MessageTarget<'_>,
) -> ApiResult<Message> {
    match target {
        MessageTarget::Local(location) => {
            state
                .actors
                .delete_message(
                    location.text_channel_id,
                    location.message_id,
                    session.authorization(),
                )
                .await
        }
        MessageTarget::Remote(message_ref) => federation::request!(
            state,
            &message_ref.host,
            Some(session),
            FederationWsRequest::MessagesDelete {
                message_id: message_ref.id,
            },
            FederationWsReply::MessagesDelete(message) => message
        ),
    }
}

/// Auth requirements for message operations.
///
/// Requests for another host only require client auth here, since the
/// owning host authorizes them.
pub mod auth {
    use super::*;
    use crate::auth::Requirement as Req;
    use crate::or;

    /// Members of the text channel's server or DM channel.
    pub(crate) fn owner_member(host: &Host, owner: TextChannelOwner) -> Req {
        match owner {
            TextChannelOwner::Server(server_id) => {
                Req::ServerMember(ServerRef::new(host.clone(), server_id))
            }
            TextChannelOwner::DmChannel(dm_channel_id) => Req::DmChannelMember(
                DmChannelRef::new(host.clone(), dm_channel_id),
            ),
        }
    }

    /// Members read messages, and so do host admins, except in DM channels.
    pub(crate) fn owner_reader(host: &Host, owner: TextChannelOwner) -> Req {
        let member = owner_member(host, owner);
        match owner {
            TextChannelOwner::Server(_) => member.or_admin(),
            TextChannelOwner::DmChannel(_) => member,
        }
    }

    /// Server admins moderate their servers' messages. DM channels have no
    /// moderators, so only authors delete their messages there.
    fn owner_moderator(host: &Host, owner: TextChannelOwner) -> Req {
        match owner {
            TextChannelOwner::Server(server_id) => {
                Req::ServerAdmin(ServerRef::new(host.clone(), server_id))
            }
            TextChannelOwner::DmChannel(_) => Req::Never,
        }
    }

    async fn text_channel_member(
        state: &AppState,
        text_channel_id: TextChannelId,
    ) -> ApiResult<Req> {
        let owner = queries::channels::get_owner_by_text_channel(
            &state.db_pool,
            text_channel_id,
        )
        .await?;
        Ok(owner_member(state.config.public_host(), owner))
    }

    async fn message_member(
        state: &AppState,
        message_id: MessageId,
    ) -> ApiResult<Req> {
        let location = queries::messages::get_location(
            &state.db_pool,
            state.config.public_host(),
            message_id,
        )
        .await?;
        Ok(owner_member(&location.host, location.owner))
    }

    fn delete_base(location: &MessageLocation) -> Req {
        let moderator = owner_moderator(&location.host, location.owner);
        match &location.author {
            Some(author) => or!(Req::User(author.clone()), moderator),
            None => moderator,
        }
    }

    fn update_base(location: &MessageLocation) -> Req {
        match &location.author {
            Some(author) => crate::and!(
                Req::User(author.clone()),
                owner_member(&location.host, location.owner)
            ),
            None => Req::Never,
        }
    }

    pub fn update(target: &MessageTarget) -> Req {
        match target {
            MessageTarget::Local(location) => {
                update_base(location).client_only()
            }
            MessageTarget::Remote(_) => Req::Client,
        }
    }
    /// For a remote channel, that users post as themselves. The rest is
    /// checked by the channel's actor.
    pub fn create(
        state: &AppState,
        text_channel_ref: &TextChannelRef,
        author: &UserRef,
    ) -> Req {
        if state.config.locality(&text_channel_ref.host).is_remote() {
            // Their host may not know yet that the user was deleted
            return Req::User(author.clone()).client_only();
        }
        Req::Client
    }

    pub async fn get_by_text_channel(
        state: &AppState,
        text_channel_ref: &TextChannelRef,
    ) -> ApiResult<Req> {
        if state.config.locality(&text_channel_ref.host).is_remote() {
            return Ok(Req::Client);
        }
        let owner = queries::channels::get_owner_by_text_channel(
            &state.db_pool,
            text_channel_ref.id,
        )
        .await?;
        Ok(owner_reader(&text_channel_ref.host, owner).client_only())
    }

    pub async fn get_by_id(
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
        Ok(owner_reader(&location.host, location.owner).client_only())
    }

    /// Host admins have no say over DM channels' messages.
    pub(crate) fn delete_local(location: &MessageLocation) -> Req {
        match location.owner {
            TextChannelOwner::Server(_) => delete_base(location).or_admin(),
            TextChannelOwner::DmChannel(_) => delete_base(location),
        }
    }

    pub fn delete(target: &MessageTarget) -> Req {
        match target {
            MessageTarget::Local(location) => {
                delete_local(location).client_only()
            }
            MessageTarget::Remote(_) => Req::Client,
        }
    }

    pub mod federated {
        use super::*;

        pub fn update(location: &MessageLocation) -> Req {
            update_base(location).federated_only()
        }
        pub async fn get_by_text_channel(
            state: &AppState,
            text_channel_id: TextChannelId,
        ) -> ApiResult<Req> {
            let base = text_channel_member(state, text_channel_id).await?;
            Ok(base.federated_only())
        }

        pub async fn get_by_id(
            state: &AppState,
            message_id: MessageId,
        ) -> ApiResult<Req> {
            let base = message_member(state, message_id).await?;
            Ok(base.federated_only())
        }

        pub fn delete(location: &MessageLocation) -> Req {
            // TODO: Check if the author is from the same host as the server
            delete_base(location).federated_only()
        }
    }
}

/// Edit a message by ID.
pub async fn update(
    state: &AppState,
    session: &Session,
    message_update: &runelink_types::message::MessageUpdate,
    target: MessageTarget<'_>,
) -> ApiResult<Message> {
    match target {
        MessageTarget::Local(location) => {
            state
                .actors
                .update_message(
                    location.text_channel_id,
                    location.message_id,
                    message_update.clone(),
                    session.authorization(),
                )
                .await
        }
        MessageTarget::Remote(message_ref) => federation::request!(
            state,
            &message_ref.host,
            Some(session),
            FederationWsRequest::MessagesUpdate {
                message_id: message_ref.id,
                message_update: message_update.clone(),
            },
            FederationWsReply::MessagesUpdate(message) => message
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn message_page_limits_default_and_are_lowered_to_the_maximum() {
        assert_eq!(message_page_limit(None, 100).unwrap(), 50);
        assert_eq!(message_page_limit(None, 20).unwrap(), 20);
        assert_eq!(message_page_limit(Some(500), 100).unwrap(), 100);
        assert_eq!(message_page_limit(Some(5), 100).unwrap(), 5);
        assert!(matches!(
            message_page_limit(Some(0), 100),
            Err(ApiError::BadRequest(_))
        ));
    }
}
