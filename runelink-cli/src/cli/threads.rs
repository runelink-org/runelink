use std::collections::HashSet;

use reqwest::StatusCode;
use runelink_client::{Error as ClientError, requests};
use runelink_types::{
    channel::{ServerChannel, TextChannelRef},
    message::NewMessage,
    server::ServerRef,
    thread::{
        NewServerThread, ServerThread, ServerThreadRef, ServerThreadUpdate,
    },
};

use crate::{
    error::CliError,
    util::{ShowIds, UserNames, format_timestamp, list_label},
};

use super::{
    channels::{ChannelCreateArgs, ChannelEditArgs},
    context::CliContext,
    input::{
        is_non_interactive, missing_argument, read_input, unwrap_or_prompt,
    },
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

/// The threads to show beneath `channels`: the active ones whose text
/// channels are in `joined`, or with `None`, all of them, including archived
/// ones.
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
                requests::threads::fetch_by_channel(
                    ctx.client,
                    &api_url,
                    &access_token,
                    &channel.to_ref(),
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
    let starter_message_id = unwrap_or_prompt(
        args.message_id,
        "ID of the message to start from",
        "--message-id",
    )?;
    let body = match (&args.body, args.no_body) {
        (Some(body), _) => Some(body.clone()),
        (None, true) => None,
        // A thread without messages can't be joined until it has one
        (None, false) if is_non_interactive() => {
            return Err(missing_argument("--body or --no-body"));
        }
        (None, false) => {
            read_input("First message (leave blank for none):\n> ")?
        }
    };
    if body.is_none() && args.idempotency_key.is_some() {
        return Err(CliError::InvalidArgument(
            "--idempotency-key is for the first message, so it needs a body."
                .into(),
        ));
    }
    let new_thread = NewServerThread {
        starter_message_id: Some(starter_message_id),
        title: args.title.clone(),
        metadata: args.metadata.value()?,
        first_message: body.map(|body| NewMessage {
            author: account.user_ref.clone(),
            body,
            reply_to: None,
            metadata: None,
            idempotency_key: args.idempotency_key,
        }),
    };
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let created = requests::threads::create(
        ctx.client,
        &api_url,
        &access_token,
        &channel.to_ref(),
        &new_thread,
    )
    .await?;
    ctx.output(&created, || {
        println!(
            "Created thread: {}",
            thread_label(&created.thread, ctx.show_ids)
        );
        if let Some(message) = &created.first_message {
            let label =
                list_label("Sent message", ctx.show_ids.own(message.id));
            println!("{label}: {}", message.content.body().unwrap_or_default());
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
