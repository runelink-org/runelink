//! Threads beneath server channels. Membership of a thread is a read position
//! in its text channel, which the member's home host keeps.

use runelink_types::{
    channel::{ServerChannelId, ServerChannelRef, TextChannelOwner},
    read_position::{MessagePosition, OwnedReadPosition, ReadPosition},
    server::ServerRef,
    thread::{
        CreatedServerThread, NewServerThread, ServerThread, ServerThreadId,
        ServerThreadPage, ServerThreadPageQuery, ServerThreadRef,
        ServerThreadUpdate,
    },
    user::UserRef,
    ws::{FederationWsReply, FederationWsRequest},
};

use super::{federation, read_positions};
use crate::{
    auth::Session,
    config::Locality,
    db,
    error::{ApiError, ApiResult},
    queries::{self, read_positions::PositionScope},
    state::AppState,
};

/// The session's user, who starts and joins threads.
fn user(session: &Session) -> ApiResult<&UserRef> {
    session
        .user_ref
        .as_ref()
        .ok_or_else(|| ApiError::Forbidden("Threads need a user".into()))
}

/// A member's read position in a thread, at one of its messages, or at none.
fn thread_position(
    thread: &ServerThread,
    message: Option<MessagePosition>,
) -> OwnedReadPosition {
    OwnedReadPosition {
        owner: TextChannelOwner::Server(thread.server_id),
        channel_id: Some(thread.parent_channel_id),
        thread_id: Some(thread.id),
        read_position: ReadPosition::new(thread.text_channel_ref(), message),
    }
}

/// Start a thread beneath a server channel. The creator's home host joins
/// them to it, at its first message, if they sent one, before this returns.
/// Failing to join fails the request, though the thread was created, so that
/// a retry with the idempotency key of a message sent with it gets the thread
/// and joins it. Without such a key, a retry can't get the thread, so the
/// failure is only logged. A retry also joins a creator who left meanwhile.
pub async fn create(
    state: &AppState,
    session: &Session,
    channel_ref: &ServerChannelRef,
    new_thread: &NewServerThread,
) -> ApiResult<CreatedServerThread> {
    let created = start(state, session, channel_ref, new_thread).await?;
    if state.config.locality(&user(session)?.host).is_local() {
        let message =
            created
                .first_message
                .as_ref()
                .map(|message| MessagePosition {
                    id: message.id,
                    created_at: message.created_at,
                });
        let position = thread_position(&created.thread, message);
        let retryable = new_thread
            .first_message
            .iter()
            .chain(&new_thread.starter_message)
            .any(|message| message.idempotency_key.is_some());
        match read_positions::join(state, session, &position).await {
            Err(error) if !retryable => log::warn!(
                "Failed to join the creator to thread {}: {error}",
                created.thread.id
            ),
            result => result?,
        }
    }
    Ok(created)
}

async fn start(
    state: &AppState,
    session: &Session,
    channel_ref: &ServerChannelRef,
    new_thread: &NewServerThread,
) -> ApiResult<CreatedServerThread> {
    match state.config.locality(&channel_ref.host) {
        Locality::Local => {
            let creator = user(session)?.clone();
            let server_id = queries::channels::get_server_id(
                &*state.db_pool,
                channel_ref.id,
            )
            .await?;
            state
                .actors
                .create_thread(
                    server_id,
                    channel_ref.id,
                    new_thread.clone(),
                    creator,
                    session.authorization(),
                )
                .await
        }
        Locality::Remote(host) => {
            let created = federation::request!(
                state,
                host,
                Some(session),
                FederationWsRequest::ThreadsCreate {
                    channel_id: channel_ref.id,
                    new_thread: Box::new(new_thread.clone()),
                },
                FederationWsReply::ThreadsCreate(created) => *created
            )?;
            // The creator joins the thread it gives
            if created.thread.parent_channel_id != channel_ref.id {
                return Err(ApiError::Internal(format!(
                    "{host} started the thread in another channel"
                )));
            }
            Ok(created)
        }
    }
}

/// The threads in a server that aren't archived.
pub async fn get_by_server(
    state: &AppState,
    session: &Session,
    server_ref: &ServerRef,
) -> ApiResult<Vec<ServerThread>> {
    match state.config.locality(&server_ref.host) {
        Locality::Local => {
            queries::threads::list_active_by_servers(
                &*state.db_pool,
                &server_ref.host,
                &[server_ref.id],
            )
            .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ThreadsGetByServer {
                server_id: server_ref.id,
            },
            FederationWsReply::ThreadsGetByServer(threads) => threads
        ),
    }
}

/// The most threads a page holds, and how many it holds by default.
const MAX_PAGE_LIMIT: u32 = 100;
const DEFAULT_PAGE_LIMIT: u32 = 50;

/// A page of the threads beneath a server channel. A page filtered by
/// whether the session user joined its threads, or with their unread ones
/// first, needs their read positions there, which their home host gives, as
/// `read_positions` does for a peer's user.
pub async fn get_by_channel(
    state: &AppState,
    session: &Session,
    channel_ref: &ServerChannelRef,
    query: &ServerThreadPageQuery,
    read_positions: Option<Vec<ReadPosition>>,
) -> ApiResult<ServerThreadPage> {
    let needs_positions = query.joined.is_some() || query.unread_first;
    let read_positions = match &session.user_ref {
        Some(user_ref)
            if needs_positions
                && state.config.locality(&user_ref.host).is_local() =>
        {
            Some(
                queries::read_positions::get_by_user(
                    &*state.db_pool,
                    state.config.public_host(),
                    user_ref,
                    PositionScope::Channel(channel_ref),
                )
                .await?,
            )
        }
        _ => read_positions,
    };
    match state.config.locality(&channel_ref.host) {
        Locality::Local => {
            let limit = match query.limit.unwrap_or(DEFAULT_PAGE_LIMIT) {
                0 => {
                    return Err(ApiError::BadRequest(
                        "The thread page limit must be at least 1".into(),
                    ));
                }
                limit => limit.min(MAX_PAGE_LIMIT),
            };
            if needs_positions && read_positions.is_none() {
                return Err(ApiError::BadRequest(
                    "Listing threads by whether they are joined or unread \
                    needs a user and their read positions"
                        .into(),
                ));
            }
            let read_positions = read_positions.unwrap_or_default();
            // So that a reply between the queries isn't on the page while its
            // thread is still listed as read
            let mut tx = db::begin_snapshot(&state.db_pool).await?;
            let unread_ids = match &session.user_ref {
                Some(user_ref) if query.unread_first => {
                    queries::threads::get_unread_ids(
                        &mut *tx,
                        channel_ref.id,
                        user_ref,
                        &read_positions,
                    )
                    .await?
                }
                _ => Vec::new(),
            };
            let joined = read_positions
                .iter()
                .map(|position| position.text_channel_ref.id)
                .collect::<Vec<_>>();
            queries::threads::list_page(
                &mut *tx,
                &channel_ref.host,
                channel_ref.id,
                query,
                &joined,
                &unread_ids,
                limit,
            )
            .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ThreadsGetByChannel {
                channel_id: channel_ref.id,
                page: query.clone(),
                read_positions,
            },
            FederationWsReply::ThreadsGetByChannel(page) => page
        ),
    }
}

pub async fn get_by_id(
    state: &AppState,
    session: &Session,
    thread_ref: &ServerThreadRef,
) -> ApiResult<ServerThread> {
    match state.config.locality(&thread_ref.host) {
        Locality::Local => {
            queries::threads::get_by_id(
                &*state.db_pool,
                &thread_ref.host,
                thread_ref.id,
            )
            .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ThreadsGetById {
                thread_id: thread_ref.id,
            },
            FederationWsReply::ThreadsGetById(thread) => thread
        )
        .and_then(|thread| {
            if thread.id != thread_ref.id {
                return Err(ApiError::Internal(format!(
                    "{host} sent the wrong thread"
                )));
            }
            Ok(thread)
        }),
    }
}

pub async fn update(
    state: &AppState,
    session: &Session,
    thread_ref: &ServerThreadRef,
    thread_update: &ServerThreadUpdate,
) -> ApiResult<ServerThread> {
    match state.config.locality(&thread_ref.host) {
        Locality::Local => {
            let server_id =
                queries::threads::get_access(&*state.db_pool, thread_ref.id)
                    .await?
                    .server_id;
            state
                .actors
                .update_thread(
                    server_id,
                    thread_ref.id,
                    thread_update.clone(),
                    session.authorization(),
                )
                .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ThreadsUpdate {
                thread_id: thread_ref.id,
                thread_update: thread_update.clone(),
            },
            FederationWsReply::ThreadsUpdate(thread) => thread
        ),
    }
}

pub async fn delete(
    state: &AppState,
    session: &Session,
    thread_ref: &ServerThreadRef,
) -> ApiResult<()> {
    match state.config.locality(&thread_ref.host) {
        Locality::Local => {
            let server_id =
                queries::threads::get_access(&*state.db_pool, thread_ref.id)
                    .await?
                    .server_id;
            state
                .actors
                .delete_thread(
                    server_id,
                    thread_ref.id,
                    session.authorization(),
                )
                .await
        }
        Locality::Remote(host) => federation::request!(
            state,
            host,
            Some(session),
            FederationWsRequest::ThreadsDelete {
                thread_id: thread_ref.id,
            },
            FederationWsReply::ThreadsDelete => ()
        ),
    }
}

/// Join the session user to a thread at its latest message, or at no message
/// in a thread without any.
pub async fn join(
    state: &AppState,
    session: &Session,
    thread_ref: &ServerThreadRef,
) -> ApiResult<()> {
    let thread = get_by_id(state, session, thread_ref).await?;
    read_positions::join(
        state,
        session,
        &thread_position(&thread, thread.latest_message),
    )
    .await
}

/// Remove the session user from a thread.
pub async fn leave(
    state: &AppState,
    session: &Session,
    thread_ref: &ServerThreadRef,
) -> ApiResult<()> {
    read_positions::leave(state, session, thread_ref).await
}

/// Auth requirements for thread operations.
///
/// Requests for another host only require client auth here, since the
/// owning host authorizes them.
pub mod auth {
    use super::*;
    use crate::auth::Requirement as Req;
    use crate::ops::channels;
    use crate::{and, or};

    /// Threads' creators, while they are members, and those who can edit the
    /// parent channel.
    fn update_base(server_ref: ServerRef, creator: Option<UserRef>) -> Req {
        let editor = Req::ServerAdmin(server_ref.clone());
        match creator {
            Some(creator) => or!(
                and!(Req::User(creator), Req::ServerMember(server_ref)),
                editor
            ),
            None => editor,
        }
    }

    /// The server of a local thread, and what else its permissions depend
    /// on.
    async fn access(
        state: &AppState,
        thread_id: ServerThreadId,
    ) -> ApiResult<(ServerRef, queries::threads::ThreadAccess)> {
        let access =
            queries::threads::get_access(&*state.db_pool, thread_id).await?;
        Ok((state.config.local_ref(access.server_id), access))
    }

    /// Those who can edit the parent channel, and for posts, those who can
    /// update them too.
    fn delete_base(
        server_ref: ServerRef,
        access: queries::threads::ThreadAccess,
    ) -> Req {
        if access.is_post {
            update_base(server_ref, access.creator)
        } else {
            Req::ServerAdmin(server_ref)
        }
    }

    /// Members start threads, as themselves.
    pub async fn create(
        state: &AppState,
        channel_ref: &ServerChannelRef,
    ) -> ApiResult<Req> {
        if state.config.locality(&channel_ref.host).is_remote() {
            return Ok(Req::Client);
        }
        let server_ref =
            channels::auth::local_server_ref(state, channel_ref.id).await?;
        Ok(Req::ServerMember(server_ref).client_only())
    }

    pub fn get_by_server(server_ref: &ServerRef) -> Req {
        Req::ServerMember(server_ref.clone())
            .or_admin()
            .client_only()
    }

    pub async fn get_by_id(
        state: &AppState,
        thread_ref: &ServerThreadRef,
    ) -> ApiResult<Req> {
        if state.config.locality(&thread_ref.host).is_remote() {
            return Ok(Req::Client);
        }
        let (server_ref, _) = access(state, thread_ref.id).await?;
        Ok(Req::ServerMember(server_ref).or_admin().client_only())
    }

    pub async fn update(
        state: &AppState,
        thread_ref: &ServerThreadRef,
    ) -> ApiResult<Req> {
        if state.config.locality(&thread_ref.host).is_remote() {
            return Ok(Req::Client);
        }
        let (server_ref, access) = access(state, thread_ref.id).await?;
        Ok(update_base(server_ref, access.creator)
            .or_admin()
            .client_only())
    }

    pub async fn delete(
        state: &AppState,
        thread_ref: &ServerThreadRef,
    ) -> ApiResult<Req> {
        if state.config.locality(&thread_ref.host).is_remote() {
            return Ok(Req::Client);
        }
        let (server_ref, access) = access(state, thread_ref.id).await?;
        Ok(delete_base(server_ref, access).or_admin().client_only())
    }

    /// Those who can read a thread join it.
    pub async fn join(
        state: &AppState,
        thread_ref: &ServerThreadRef,
    ) -> ApiResult<Req> {
        get_by_id(state, thread_ref).await
    }

    /// Users leave threads by dropping their own read positions, which only
    /// exist in threads they can read.
    pub fn leave() -> Req {
        Req::Client
    }

    pub mod federated {
        use super::*;
        use runelink_types::server::ServerId;

        pub async fn create(
            state: &AppState,
            channel_id: ServerChannelId,
        ) -> ApiResult<Req> {
            let server_ref =
                channels::auth::local_server_ref(state, channel_id).await?;
            Ok(Req::ServerMember(server_ref).federated_only())
        }

        pub fn get_by_server(state: &AppState, server_id: ServerId) -> Req {
            Req::ServerMember(state.config.local_ref(server_id))
                .federated_only()
        }

        pub async fn get_by_id(
            state: &AppState,
            thread_id: ServerThreadId,
        ) -> ApiResult<Req> {
            let (server_ref, _) = access(state, thread_id).await?;
            Ok(Req::ServerMember(server_ref).federated_only())
        }

        pub async fn update(
            state: &AppState,
            thread_id: ServerThreadId,
        ) -> ApiResult<Req> {
            let (server_ref, access) = access(state, thread_id).await?;
            Ok(update_base(server_ref, access.creator).federated_only())
        }

        pub async fn delete(
            state: &AppState,
            thread_id: ServerThreadId,
        ) -> ApiResult<Req> {
            let (server_ref, access) = access(state, thread_id).await?;
            Ok(delete_base(server_ref, access).federated_only())
        }
    }
}
