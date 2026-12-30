use std::collections::HashSet;

use reqwest::{Client, StatusCode};
use runelink_client::{Error as ClientError, requests};
use runelink_types::{
    channel::{ServerChannel, TextChannelRef},
    message::NewMessage,
    server::ServerRef,
    thread::{
        NewServerThread, ServerThread, ServerThreadPageCursor,
        ServerThreadPageQuery, ServerThreadRef, ServerThreadSort,
        ServerThreadUpdate, SortDirection,
    },
};

use crate::{
    error::CliError,
    util::{ShowIds, UserNames, format_timestamp, list_label},
};

use super::{
    attachments::{Uploads, body_or_prompt, check_not_empty},
    channels::{ChannelCreateArgs, ChannelEditArgs, PostListArgs},
    context::CliContext,
    input::{
        is_non_interactive, missing_argument, read_input, unwrap_or_prompt,
    },
    messages::{print_message, text_channel_of},
    metadata::read_metadata,
    select::{Choices, Selection, get_channel_selection_with_inputs},
};

/// Format a thread for lists and confirmations, with its optional ID, or its
/// text channel's for raw IDs.
pub fn thread_label(thread: &ServerThread, show_ids: ShowIds) -> String {
    let title = match thread.is_archived() {
        true => format!("{thread} (archived)"),
        false => thread.to_string(),
    };
    list_label(
        title,
        show_ids.pick(thread.id, Some(thread.text_channel_id)),
    )
}

pub async fn fetch_thread(
    ctx: &mut CliContext<'_>,
    thread_ref: &ServerThreadRef,
) -> Result<ServerThread, CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    Ok(requests::threads::fetch_by_id(
        ctx.client,
        &api_url,
        &access_token,
        thread_ref,
    )
    .await?)
}

/// The text channels the user has read positions in, which include the
/// threads they are in, or `None` with `--all-threads`, which shows every
/// thread.
pub async fn joined_text_channels(
    ctx: &mut CliContext<'_>,
) -> Result<Option<HashSet<TextChannelRef>>, CliError> {
    if ctx.all_threads {
        return Ok(None);
    }
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let summaries = requests::read_positions::fetch_all(
        ctx.client,
        &api_url,
        &access_token,
    )
    .await?;
    Ok(Some(
        summaries
            .into_iter()
            .map(|summary| summary.text_channel_ref)
            .collect(),
    ))
}

/// Every thread beneath a channel, including archived ones, or with
/// `only_joined` those the user is in, latest activity first.
pub async fn fetch_channel_threads(
    client: &Client,
    api_url: &str,
    access_token: &str,
    channel: &ServerChannel,
    only_joined: bool,
) -> Result<Vec<ServerThread>, CliError> {
    let mut threads = Vec::new();
    // Oldest first, so that activity meanwhile doesn't move threads between
    // pages
    let mut query = ServerThreadPageQuery {
        sort: ServerThreadSort::Created,
        direction: SortDirection::Ascending,
        joined: only_joined.then_some(true),
        ..Default::default()
    };
    loop {
        let page = requests::threads::fetch_by_channel(
            client,
            api_url,
            access_token,
            &channel.to_ref(),
            &query,
        )
        .await?;
        threads.extend(page.threads);
        let order = |cursor: ServerThreadPageCursor| {
            (cursor.after_time, cursor.after_id.as_uuid())
        };
        match page.next {
            // Pages oldest first only move forward
            Some(cursor)
                if query.cursor().ok().flatten().is_some_and(|previous| {
                    order(cursor) <= order(previous)
                }) =>
            {
                return Err(CliError::InvalidArgument(format!(
                    "{} gave a page of threads out of order.",
                    channel.host
                )));
            }
            Some(cursor) => query = query.after(cursor),
            None => break,
        }
    }
    // As hosts list them by default
    threads.sort_by_key(|thread| {
        std::cmp::Reverse((
            thread
                .latest_message
                .map_or(thread.created_at, |message| message.created_at),
            thread.id.as_uuid(),
        ))
    });
    Ok(threads)
}

/// The threads to show beneath `channels`: the active ones whose text
/// channels are in `joined`, or with `None`, all of them, including archived
/// ones. Posts are listed with `channel posts` instead.
pub async fn fetch_threads(
    ctx: &mut CliContext<'_>,
    channels: &[ServerChannel],
    joined: Option<&HashSet<TextChannelRef>>,
) -> Result<Vec<ServerThread>, CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let mut threads = Vec::new();
    let Some(joined) = joined else {
        for channel in channels.iter().filter(|channel| channel.is_text()) {
            threads.extend(
                fetch_channel_threads(
                    ctx.client,
                    &api_url,
                    &access_token,
                    channel,
                    false,
                )
                .await?,
            );
        }
        return Ok(threads);
    };
    let mut server_refs = Vec::new();
    for server_ref in channels.iter().map(ServerChannel::server_ref) {
        if !server_refs.contains(&server_ref) {
            server_refs.push(server_ref);
        }
    }
    for server_ref in &server_refs {
        threads.extend(
            requests::threads::fetch_by_server(
                ctx.client,
                &api_url,
                &access_token,
                server_ref,
            )
            .await?,
        );
    }
    threads.retain(|thread| joined.contains(&thread.text_channel_ref()));
    Ok(threads)
}

/// Start a thread from a message, in the channel that `args` names, or one
/// chosen from `server_ref` or a prompt.
pub async fn create(
    ctx: &mut CliContext<'_>,
    args: &ChannelCreateArgs,
    server_ref: Option<&ServerRef>,
) -> Result<(), CliError> {
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    let (server_id, host) = match server_ref {
        Some(server_ref) => {
            (Some(server_ref.id), Some(server_ref.host.as_str()))
        }
        None => (args.server_id, args.host.as_deref()),
    };
    let Selection::Channel(channel) = get_channel_selection_with_inputs(
        ctx,
        args.channel_id,
        None,
        server_id,
        host,
        Choices::Parents,
        "--channel-id",
    )
    .await?
    else {
        return Err(CliError::InvalidArgument(
            "Threads start from messages in channels.".into(),
        ));
    };
    if channel.is_forum() {
        return create_post(ctx, args, &channel).await;
    }
    let starter_message_id = unwrap_or_prompt(
        args.message_id,
        "ID of the message to start from",
        "--message-id",
    )?;
    let body = match (&args.body, args.no_body) {
        (Some(body), _) => Some(body.clone()),
        (None, _) if !args.attach.is_empty() => Some(String::new()),
        (None, true) => None,
        (None, false) if is_non_interactive() => {
            return Err(missing_argument("--body or --no-body"));
        }
        (None, false) => {
            read_input("First message (leave blank for none):\n> ")?
        }
    };
    if body.is_none()
        && (args.idempotency_key.is_some()
            || args.message_metadata.is_some()
            || args.profile_id.is_some()
            || args.displayed_time.is_some())
    {
        return Err(CliError::InvalidArgument(
            "--idempotency-key, --message-metadata, --profile-id, and \
             --displayed-time are for the first message, so they need a body."
                .into(),
        ));
    }
    let message_metadata = read_metadata(args.message_metadata.as_deref())?;
    if let Some(body) = &body {
        check_not_empty(body, args.attach.len(), message_metadata.as_ref())?;
    }
    let metadata = args.metadata.value()?;
    // Threads store files with their parent channel's
    let uploads = Uploads::upload(
        ctx,
        &text_channel_of(&channel, ctx.show_ids)?,
        &args.attach,
    )
    .await?;
    let new_thread = NewServerThread {
        starter_message_id: Some(starter_message_id),
        starter_message: None,
        title: args.title.clone(),
        metadata,
        first_message: body.map(|body| NewMessage {
            author: account.user_ref.clone(),
            body,
            reply_to: None,
            metadata: message_metadata,
            attachments: uploads.asset_ids.clone(),
            idempotency_key: args.idempotency_key,
            profile_id: args.profile_id,
            displayed_created_at: args.displayed_time,
        }),
    };
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let result = requests::threads::create(
        ctx.client,
        &api_url,
        &access_token,
        &channel.to_ref(),
        &new_thread,
    )
    .await;
    let created = uploads
        .keep_attached(ctx, result, |created| created.first_message.as_ref())
        .await?;
    ctx.output(&created, || {
        println!(
            "Created thread: {}",
            thread_label(&created.thread, ctx.show_ids)
        );
        if let Some(message) = &created.first_message {
            print_message(
                "Sent message",
                message.content.body().unwrap_or_default(),
                message,
                ctx.show_ids,
            );
        }
    })
}

/// Start a post in a forum, with its title and body.
async fn create_post(
    ctx: &mut CliContext<'_>,
    args: &ChannelCreateArgs,
    channel: &ServerChannel,
) -> Result<(), CliError> {
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    if args.message_id.is_some() {
        return Err(CliError::InvalidArgument(
            "Posts start with a new message, from --body or --attach.".into(),
        ));
    }
    let title = unwrap_or_prompt(args.title.clone(), "Title", "--title")?;
    let metadata = args.metadata.value()?;
    let message_metadata = read_metadata(args.message_metadata.as_deref())?;
    let body = body_or_prompt(
        &args.body,
        args.no_body,
        &args.attach,
        message_metadata.as_ref(),
        "Body",
    )?;
    let uploads = Uploads::upload(
        ctx,
        &text_channel_of(channel, ctx.show_ids)?,
        &args.attach,
    )
    .await?;
    let new_thread = NewServerThread {
        starter_message_id: None,
        starter_message: Some(NewMessage {
            author: account.user_ref.clone(),
            body,
            reply_to: None,
            metadata: message_metadata,
            attachments: uploads.asset_ids.clone(),
            idempotency_key: args.idempotency_key,
            profile_id: args.profile_id,
            displayed_created_at: args.displayed_time,
        }),
        title: Some(title),
        metadata,
        first_message: None,
    };
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let result = requests::threads::create(
        ctx.client,
        &api_url,
        &access_token,
        &channel.to_ref(),
        &new_thread,
    )
    .await;
    let created = uploads
        .keep_attached(ctx, result, |created| created.starter_message.as_ref())
        .await?;
    ctx.output(&created, || {
        println!(
            "Started post: {}",
            post_label(&created.thread, ctx.show_ids)
        );
        if let Some(message) = &created.starter_message {
            print_message(
                "Sent message",
                message.content.body().unwrap_or_default(),
                message,
                ctx.show_ids,
            );
        }
    })
}

/// Format a post for lists and confirmations, which shows whether it is
/// closed.
fn post_label(thread: &ServerThread, show_ids: ShowIds) -> String {
    let title = match thread.is_archived() {
        true => format!("{thread} (closed)"),
        false => thread.to_string(),
    };
    list_label(
        title,
        show_ids.pick(thread.id, Some(thread.text_channel_id)),
    )
}

/// List a page of a forum's posts, sorted and filtered as `args` says.
pub async fn list_posts(
    ctx: &mut CliContext<'_>,
    args: &PostListArgs,
) -> Result<(), CliError> {
    ctx.account.ok_or(CliError::MissingAccount)?;
    let Selection::Channel(channel) = get_channel_selection_with_inputs(
        ctx,
        args.channel_id,
        None,
        args.server_id,
        args.host.as_deref(),
        Choices::Forums,
        "--channel-id",
    )
    .await?
    else {
        return Err(CliError::InvalidArgument(
            "Posts are listed by their forum.".into(),
        ));
    };
    if !channel.is_forum() {
        return Err(CliError::InvalidArgument("That isn't a forum.".into()));
    }
    for (flag, text) in [("--title", &args.title), ("--creator", &args.creator)]
    {
        if text.as_deref().is_some_and(|text| text.trim().is_empty()) {
            return Err(CliError::InvalidArgument(format!(
                "{flag} needs text to search for."
            )));
        }
    }
    let query = ServerThreadPageQuery {
        sort: match args.created {
            true => ServerThreadSort::Created,
            false => ServerThreadSort::LatestActivity,
        },
        direction: match args.ascending {
            true => SortDirection::Ascending,
            false => SortDirection::Descending,
        },
        unread_first: args.unread_first,
        archived: match (args.closed, args.all) {
            (true, _) => Some(true),
            (_, true) => None,
            _ => Some(false),
        },
        joined: match (args.joined, args.not_joined) {
            (true, _) => Some(true),
            (_, true) => Some(false),
            _ => None,
        },
        title: args.title.clone(),
        creator: args.creator.clone(),
        creator_exact: args.creator_exact,
        after_time: args.after_time,
        after_id: args.after_id,
        after_unread: args.after_unread,
        limit: args.limit,
    };
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let page = requests::threads::fetch_by_channel(
        ctx.client,
        &api_url,
        &access_token,
        &channel.to_ref(),
        &query,
    )
    .await?;
    ctx.output(&page, || {
        if page.threads.is_empty() {
            println!("No posts.");
        }
        for thread in &page.threads {
            println!("{}", post_label(thread, ctx.show_ids));
        }
        if let Some(ServerThreadPageCursor {
            after_time,
            after_id,
            after_unread,
        }) = page.next
        {
            let after_time = after_time
                .format(&time::format_description::well_known::Rfc3339)
                .unwrap_or_default();
            let after_unread =
                if after_unread { " --after-unread" } else { "" };
            println!(
                "More with: --after-time {after_time} --after-id {after_id}\
                {after_unread}"
            );
        }
    })
}

/// Edit a thread's title or metadata, or archive or reopen it.
pub async fn edit(
    ctx: &mut CliContext<'_>,
    thread: &ServerThread,
    args: &ChannelEditArgs,
) -> Result<(), CliError> {
    if args.description.is_some() || args.clear_description {
        return Err(CliError::InvalidArgument(
            "Threads have no description.".into(),
        ));
    }
    let title = match (&args.title, args.clear_title) {
        (Some(title), _) => Some(Some(title.clone())),
        (None, true) => Some(None),
        (None, false) => None,
    };
    let archived = match (args.archive, args.reopen) {
        (true, _) => Some(true),
        (_, true) => Some(false),
        _ => None,
    };
    let update = ServerThreadUpdate {
        expected_updated_at: thread.updated_at,
        title,
        metadata: args.metadata.patch()?,
        archived,
    };
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let updated = requests::threads::update(
        ctx.client,
        &api_url,
        &access_token,
        &thread.to_ref(),
        &update,
    )
    .await?;
    ctx.output(&updated, || {
        let action = match archived {
            Some(true) => "Archived",
            Some(false) => "Reopened",
            None => "Updated",
        };
        println!("{action} thread: {}", thread_label(&updated, ctx.show_ids))
    })
}

pub async fn delete(
    ctx: &mut CliContext<'_>,
    thread: &ServerThread,
) -> Result<(), CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    requests::threads::delete(
        ctx.client,
        &api_url,
        &access_token,
        &thread.to_ref(),
    )
    .await?;
    ctx.message(format!(
        "Deleted thread: {}",
        thread_label(thread, ctx.show_ids)
    ));
    Ok(())
}

pub async fn join(
    ctx: &mut CliContext<'_>,
    thread: &ServerThread,
) -> Result<(), CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    requests::threads::join(
        ctx.client,
        &api_url,
        &access_token,
        &thread.to_ref(),
    )
    .await?;
    ctx.message(format!(
        "Joined thread: {}",
        thread_label(thread, ctx.show_ids)
    ));
    Ok(())
}

/// Leave a thread, which needs only its reference, so that leaving works
/// while its host is down or after it was deleted.
pub async fn leave(
    ctx: &mut CliContext<'_>,
    thread_ref: &ServerThreadRef,
    label: Option<String>,
) -> Result<(), CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    requests::threads::leave(ctx.client, &api_url, &access_token, thread_ref)
        .await
        .map_err(not_in_thread)?;
    ctx.message(match label {
        Some(label) => format!("Left thread: {label}"),
        None => "Left thread.".into(),
    });
    Ok(())
}

/// Hosts know of no read position in a thread the user isn't in.
pub fn not_in_thread(error: ClientError) -> CliError {
    match error {
        ClientError::Status(StatusCode::NOT_FOUND, _) => CliError::NotFound(
            "You aren't in that thread. Join it with `rune channel join`."
                .into(),
        ),
        error => error.into(),
    }
}

pub fn print_thread(thread: &ServerThread, user_names: UserNames) {
    match thread.title {
        Some(_) => println!("Title: {thread}"),
        None => println!("Title: {thread} (from its message)"),
    }
    println!("Kind: thread");
    println!("ID: {}", thread.id);
    println!("Text channel ID: {}", thread.text_channel_id);
    println!("Parent channel ID: {}", thread.parent_channel_id);
    println!("Server ID: {}", thread.server_id);
    if let Some(starter_message_id) = thread.starter_message_id {
        println!("Starter message ID: {starter_message_id}");
    }
    if let Some(creator) = &thread.creator {
        println!("Creator: {}", user_names.full(creator));
    }
    println!("Messages: {}", thread.message_count);
    if let Some(latest_message) = &thread.latest_message {
        println!(
            "Latest message: {}",
            format_timestamp(latest_message.created_at)
        );
    }
    if let Some(archived_at) = thread.archived_at {
        println!("Archived: {}", format_timestamp(archived_at));
    }
    if let Some(metadata) = &thread.metadata {
        println!("Metadata: {}", serde_json::Value::from(metadata.clone()));
    }
    println!("Created: {}", format_timestamp(thread.created_at));
    println!("Updated: {}", format_timestamp(thread.updated_at));
}
