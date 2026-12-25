use std::collections::{HashMap, HashSet};

use runelink_client::requests;
use runelink_types::{
    channel::{ServerChannelRef, TextChannelRef},
    dm_channel::DmChannelContent,
    message::{MessageId, MessageRef},
    read_position::{MessagePosition, ReadPositionSummary, UNREAD_COUNT_LIMIT},
    server::{ServerId, ServerRef},
    thread::{ServerThreadId, ServerThreadRef},
};

use crate::{
    cli::select::{TreeItem, channel_tree},
    error::CliError,
    util::{ShowIds, format_timestamp, list_label, server_label},
};

use super::{context::CliContext, dms, messages::TextChannelArgs, threads};

#[derive(clap::Args, Debug)]
pub struct ReadStateArgs {
    #[clap(subcommand)]
    pub command: ReadStateCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum ReadStateCommands {
    /// List where you've read up to in every channel and DM, with how many
    /// messages are unread
    List(ReadStateListArgs),
    /// Get where you've read up to in a channel or DM
    Get(TextChannelArgs),
    /// Mark a message and everything before it read (also `message
    /// mark-read`)
    Set(MarkReadArgs),
    /// Mark a post read, without the posts before it
    MarkPost(PostReadArgs),
}

#[derive(clap::Args, Debug)]
pub struct PostReadArgs {
    /// The ID of the post, which is its thread's ID
    #[clap(long)]
    pub thread_id: ServerThreadId,
    /// The host of the post
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct ReadStateListArgs {
    /// Only list channels and DMs with unread messages
    #[clap(long, conflicts_with = "read")]
    pub unread: bool,
    /// Only list channels and DMs without unread messages
    #[clap(long)]
    pub read: bool,
    /// Only list DMs
    #[clap(long, conflicts_with_all = ["server", "server_id"])]
    pub dm: bool,
    /// Only list servers' channels
    #[clap(long)]
    pub server: bool,
    /// Only list a server's channels. Without --host, it's found among the
    /// servers you're in.
    #[clap(long)]
    pub server_id: Option<ServerId>,
    /// Only list the channels and DMs on a host, such as that of --server-id
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct MarkReadArgs {
    /// The ID of the last message read
    #[clap(long)]
    pub message_id: MessageId,
    /// The host of the message
    #[clap(long)]
    pub host: Option<String>,
}

pub async fn handle_read_state_commands(
    ctx: &mut CliContext<'_>,
    args: &ReadStateArgs,
) -> Result<(), CliError> {
    match &args.command {
        ReadStateCommands::List(list_args) => {
            let account = ctx.account.ok_or(CliError::MissingAccount)?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let mut summaries = requests::read_positions::fetch_all(
                ctx.client,
                &api_url,
                &access_token,
            )
            .await?;
            let host = list_args
                .host
                .as_deref()
                .map(|host| ctx.resource_host(Some(host)))
                .transpose()?;
            // The DMs' text channels, to keep or leave out
            let dm_text_channels = if list_args.dm || list_args.server {
                Some(
                    dms::fetch_memberships(ctx)
                        .await?
                        .iter()
                        .map(|membership| {
                            membership.dm_channel.text_channel_ref()
                        })
                        .collect::<HashSet<_>>(),
                )
            } else {
                None
            };
            // The server's host and channels, which threads' summaries name
            // as their parents
            let server_channels = match list_args.server_id {
                Some(server_id) => {
                    let server_ref = match list_args.host.as_deref() {
                        Some(host) => ServerRef::new(
                            ctx.resource_host(Some(host))?,
                            server_id,
                        ),
                        // Whichever host it's on
                        None => requests::memberships::fetch_by_user(
                            ctx.client,
                            &api_url,
                            &access_token,
                            account.user_ref.clone(),
                        )
                        .await?
                        .into_iter()
                        .map(|membership| membership.server.to_ref())
                        .find(|server_ref| server_ref.id == server_id)
                        .ok_or_else(|| {
                            CliError::NotFound(format!(
                                "You aren't in a server with ID {server_id}."
                            ))
                        })?,
                    };
                    let server = requests::servers::fetch_with_channels(
                        ctx.client,
                        &api_url,
                        &access_token,
                        &server_ref,
                    )
                    .await?;
                    Some((
                        server_ref.host,
                        server
                            .channels
                            .iter()
                            .map(|channel| channel.id)
                            .collect::<HashSet<_>>(),
                    ))
                }
                None => None,
            };
            summaries.retain(|summary| {
                let text_channel_ref = &summary.text_channel_ref;
                let is_unread = summary.unread_count > 0;
                !(list_args.unread && !is_unread)
                    && !(list_args.read && is_unread)
                    && host
                        .as_ref()
                        .is_none_or(|host| text_channel_ref.host == *host)
                    && dm_text_channels.as_ref().is_none_or(|dms| {
                        dms.contains(text_channel_ref) == list_args.dm
                    })
                    && server_channels.as_ref().is_none_or(|(host, ids)| {
                        text_channel_ref.host == *host
                            && summary
                                .channel_id
                                .is_some_and(|id| ids.contains(&id))
                    })
            });
            let groups = if ctx.json || summaries.is_empty() {
                Vec::new()
            } else {
                list_groups(ctx).await?
            };
            ctx.output(&summaries, || {
                if summaries.is_empty() {
                    println!("No channels or DMs to show.");
                    return;
                }
                print_list(&summaries, &groups);
            })?;
        }

        ReadStateCommands::Get(channel_args) => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            let text_channel =
                super::messages::resolve_text_channel(ctx, channel_args)
                    .await?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let summary = requests::read_positions::fetch_by_text_channel(
                ctx.client,
                &api_url,
                &access_token,
                &text_channel,
            )
            .await
            .map_err(|error| match channel_args.thread_id {
                Some(_) => threads::not_in_thread(error),
                None => error.into(),
            })?;
            ctx.output(&summary, || print_summary(&summary, ctx.show_ids))?;
        }

        ReadStateCommands::Set(mark_args) => {
            mark_read(ctx, mark_args).await?;
        }
        ReadStateCommands::MarkPost(post_args) => {
            mark_post_read(ctx, post_args).await?;
        }
    }
    Ok(())
}

/// Mark a post's starter message read on its own.
async fn mark_post_read(
    ctx: &mut CliContext<'_>,
    args: &PostReadArgs,
) -> Result<(), CliError> {
    ctx.account.ok_or(CliError::MissingAccount)?;
    let thread_ref = ServerThreadRef::new(
        ctx.resource_host(args.host.as_deref())?,
        args.thread_id,
    );
    let thread = threads::fetch_thread(ctx, &thread_ref).await?;
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let parent = requests::channels::fetch_by_id(
        ctx.client,
        &api_url,
        &access_token,
        &ServerChannelRef::new(thread.host.clone(), thread.parent_channel_id),
    )
    .await?;
    let starter_message_id = thread
        .starter_message_id
        .filter(|_| parent.is_forum())
        .ok_or_else(|| {
            CliError::InvalidArgument(
                "That thread isn't a post with a message to read.".into(),
            )
        })?;
    let position = requests::read_positions::mark(
        ctx.client,
        &api_url,
        &access_token,
        &MessageRef::new(thread.host.clone(), starter_message_id),
    )
    .await?;
    ctx.output(&position, || {
        println!("Marked read: {thread}");
    })
}

/// Mark a message and everything before it read, for `read-state set` and
/// `message mark-read`.
pub async fn mark_read(
    ctx: &mut CliContext<'_>,
    args: &MarkReadArgs,
) -> Result<(), CliError> {
    ctx.account.ok_or(CliError::MissingAccount)?;
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let message_ref = MessageRef::new(
        ctx.resource_host(args.host.as_deref())?,
        args.message_id,
    );
    let position = requests::read_positions::set(
        ctx.client,
        &api_url,
        &access_token,
        &message_ref,
    )
    .await?;
    ctx.output(&position, || {
        // The position ends up at a message, the one given or a later one
        let Some(message) = position.message else {
            return;
        };
        let status = if message.id == message_ref.id {
            "Marked read up to message"
        } else {
            "Already read up to a later message"
        };
        println!("{}", list_label(status, ctx.show_ids.own(message.id)));
    })?;
    Ok(())
}

fn print_summary(summary: &ReadPositionSummary, show_ids: ShowIds) {
    let position = |message: &MessagePosition| {
        list_label(
            format_timestamp(message.created_at),
            show_ids.own(message.id),
        )
    };
    match &summary.read_message {
        Some(message) => println!("Read up to: {}", position(message)),
        None => println!("Read up to: nothing"),
    }
    if let Some(message) = &summary.latest_message {
        println!("Latest message: {}", position(message));
    }
    println!("Unread: {}", unread_label(summary.unread_count));
}

/// How many messages are unread, which hosts stop counting at
/// `UNREAD_COUNT_LIMIT`.
fn unread_label(count: u32) -> String {
    match count {
        0 => "no unread messages".into(),
        1 => "1 unread message".into(),
        // Hosts stop counting at the limit, so only fewer are exact
        count if count >= UNREAD_COUNT_LIMIT => {
            format!("{}+ unread messages", UNREAD_COUNT_LIMIT - 1)
        }
        count => format!("{count} unread messages"),
    }
}

/// Some of the lines that `read-state list` prints: the DM channels, or a
/// server with its channels.
struct ListGroup {
    /// The server's label, above its indented channels
    heading: Option<String>,
    /// Its text channels, and a server's categories and active threads, in
    /// order
    entries: Vec<ListEntry>,
}

struct ListEntry {
    /// How deep in a server's categories it is
    depth: usize,
    /// None for a category
    text_channel_ref: Option<TextChannelRef>,
    label: String,
}

/// The account's DM channels as they're listed, then each of its servers by
/// title with its text channels in order. Those that can't be fetched are
/// left out, and their channels are listed by reference instead.
async fn list_groups(
    ctx: &mut CliContext<'_>,
) -> Result<Vec<ListGroup>, CliError> {
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let mut dms = ListGroup {
        heading: None,
        entries: Vec::new(),
    };
    for membership in dms::fetch_memberships(ctx).await.unwrap_or_default() {
        let dm_channel = &membership.dm_channel;
        if let Ok(label) = dms::dm_channel_label(ctx, dm_channel).await {
            let label = match dm_channel.content {
                DmChannelContent::OneToOne { .. } => format!("@{label}"),
                DmChannelContent::Group { .. } => label,
            };
            dms.entries.push(ListEntry {
                depth: 0,
                text_channel_ref: Some(dm_channel.text_channel_ref()),
                label,
            });
        }
    }
    let mut servers = Vec::new();
    let memberships = requests::memberships::fetch_by_user(
        ctx.client,
        &api_url,
        &access_token,
        account.user_ref.clone(),
    )
    .await
    .unwrap_or_default();
    for membership in memberships {
        let Ok(server) = requests::servers::fetch_with_channels(
            ctx.client,
            &api_url,
            &access_token,
            &membership.server.to_ref(),
        )
        .await
        else {
            continue;
        };
        // Archived ones too, since positions in them are kept
        let mut threads = Vec::new();
        for channel in &server.channels {
            // Of posts, only those the user is in have positions
            let is_forum = channel.is_forum();
            if channel.is_text() || is_forum {
                threads.extend(
                    threads::fetch_channel_threads(
                        ctx.client,
                        &api_url,
                        &access_token,
                        channel,
                        is_forum,
                    )
                    .await
                    .unwrap_or_default(),
                );
            }
        }
        let entries = channel_tree(&server.channels, &threads)
            .into_iter()
            .map(|(depth, item)| ListEntry {
                depth,
                text_channel_ref: match item {
                    TreeItem::Channel(channel) => channel.text_channel_ref(),
                    TreeItem::Thread(thread) => Some(thread.text_channel_ref()),
                },
                label: item.label(ctx.show_ids),
            })
            .collect();
        servers.push(ListGroup {
            heading: Some(server_label(
                &server.server,
                ctx.show_ids,
                ctx.show_hosts,
            )),
            entries,
        });
    }
    servers.sort_by(|a, b| a.heading.cmp(&b.heading));
    Ok([dms].into_iter().chain(servers).collect())
}

/// Print the summaries in `groups`, with a blank line between groups, and
/// then those of channels in none of them. Categories are only printed above
/// channels with summaries.
fn print_list(summaries: &[ReadPositionSummary], groups: &[ListGroup]) {
    let unread_counts: HashMap<_, _> = summaries
        .iter()
        .map(|summary| (&summary.text_channel_ref, summary.unread_count))
        .collect();
    let mut listed = HashSet::new();
    let mut blocks = Vec::new();
    for group in groups {
        // A server's channels are indented under it, as in `channel list`
        let indent = |depth: usize| {
            "  ".repeat(depth + usize::from(group.heading.is_some()))
        };
        let mut lines = Vec::new();
        // The categories above the entry, and whether each is printed
        let mut categories: Vec<(&ListEntry, bool)> = Vec::new();
        for entry in &group.entries {
            categories.retain(|(category, _)| category.depth < entry.depth);
            let Some(text_channel_ref) = &entry.text_channel_ref else {
                categories.push((entry, false));
                continue;
            };
            let Some(count) = unread_counts.get(text_channel_ref) else {
                continue;
            };
            listed.insert(text_channel_ref);
            for (category, printed) in &mut categories {
                if !*printed {
                    lines.push(format!(
                        "{}{}",
                        indent(category.depth),
                        category.label
                    ));
                    *printed = true;
                }
            }
            lines.push(format!(
                "{}{}: {}",
                indent(entry.depth),
                entry.label,
                unread_label(*count)
            ));
        }
        if lines.is_empty() {
            continue;
        }
        if let Some(heading) = &group.heading {
            lines.insert(0, heading.clone());
        }
        blocks.push(lines);
    }
    let mut unlisted: Vec<_> = summaries
        .iter()
        .filter(|summary| !listed.contains(&summary.text_channel_ref))
        .map(|summary| {
            format!(
                "{}: {}",
                summary.text_channel_ref,
                unread_label(summary.unread_count)
            )
        })
        .collect();
    unlisted.sort();
    if !unlisted.is_empty() {
        blocks.push(unlisted);
    }
    let blocks: Vec<_> = blocks.iter().map(|lines| lines.join("\n")).collect();
    println!("{}", blocks.join("\n\n"));
}
