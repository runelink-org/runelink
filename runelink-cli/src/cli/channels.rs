use runelink_client::requests;
use runelink_types::{
    asset::{AssetStoreLimitsUpdate, format_size},
    channel::{
        NewServerChannel, ServerChannel, ServerChannelContent, ServerChannelId,
        ServerChannelKind, ServerChannelMove,
    },
    document::DocumentUpdate,
    message::{MessageId, MessageIdempotencyKey},
    profile::ProfileId,
    server::{ServerId, ServerRef},
    thread::{ServerThread, ServerThreadId, ServerThreadRef},
};
use serde::Serialize;
use std::path::PathBuf;
use time::{OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    cli::select::{
        Choices, Selection, ServerSelectionType, TreeItem, channel_tree,
        get_channel_selection_with_inputs, get_server_selection, indented,
        select_inline, select_tree_inline, tree_order,
    },
    error::CliError,
    util::{
        ShowIds, channel_label, format_timestamp, parse_optional_host_input,
    },
};

use super::{
    context::CliContext,
    input::{read_input, unwrap_or_prompt},
    limits::LimitArg,
    messages::{TextChannelArgs, resolve_text_channel},
    threads,
};

// The word for a server channel of this kind in prompts and output
fn label(kind: ServerChannelKind) -> &'static str {
    match kind {
        ServerChannelKind::Text => "Channel",
        ServerChannelKind::Forum => "Forum",
        ServerChannelKind::Category => "Category",
        ServerChannelKind::Document => "Document",
        ServerChannelKind::Voice => "Voice channel",
    }
}

/// An index to move something to, with -1 for last. The host places indices
/// past the end last.
pub fn parse_index(input: &str) -> Result<u32, String> {
    match input {
        "-1" => Ok(u32::MAX),
        _ => input.parse().map_err(|_| {
            format!("Invalid index {input:?}, expected 0 or more, or -1.")
        }),
    }
}

// Prompt for a parent among the server root and the categories outside
// `excluded`'s subtree, skipping the prompt when only the root remains
fn select_parent(
    channels: &[ServerChannel],
    excluded: Option<ServerChannelId>,
    show_ids: ShowIds,
) -> Result<Option<ServerChannelId>, CliError> {
    // The excluded subtree follows it in tree order at a greater depth
    let mut parents = vec![(0, None)];
    let mut subtree_depth = None;
    for (depth, c) in tree_order(channels) {
        if subtree_depth.is_some_and(|d| depth > d) {
            continue;
        }
        subtree_depth = (Some(c.id) == excluded).then_some(depth);
        if subtree_depth.is_none() && c.is_category() {
            parents.push((depth + 1, Some(c)));
        }
    }
    if parents.len() == 1 {
        return Ok(None);
    }
    let (_, parent) = select_tree_inline(
        &parents,
        "Select location",
        "--parent-id or --root",
        |(depth, _)| *depth,
        |_| true,
        |(_, parent)| match parent {
            None => "(server root)".into(),
            Some(c) => channel_label(c, show_ids),
        },
    )?
    .ok_or(CliError::Cancellation)?;
    eprintln!();
    Ok(parent.map(|c| c.id))
}

#[derive(clap::Args, Debug)]
pub struct ChannelArgs {
    #[clap(subcommand)]
    pub command: ChannelCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum ChannelCommands {
    /// Edit a channel, category, or thread, or archive or reopen a thread
    Edit(ChannelEditArgs),
    /// List channels and categories, with the threads you are in beneath
    /// their channels
    List(ChannelListArgs),
    /// Get a channel, category, or thread
    Get(ChannelGetArgs),
    /// Create a channel or category, start a thread from a message, or start
    /// a post in a forum
    Create(ChannelCreateArgs),
    /// List a forum's open posts, latest activity first, or others with flags
    Posts(PostListArgs),
    /// Show the text of a document channel, or replace it
    Document(DocumentArgs),
    /// Delete a channel, an empty category, or a thread and its messages
    Delete(ChannelDeleteArgs),
    /// Move a channel or category within its server
    Move(ChannelMoveArgs),
    /// Join a thread, which adds it to your channel lists and read states, or
    /// a post, which adds it to your read states. Sending a message in a
    /// thread also joins it.
    Join(ThreadSelectArgs),
    /// Leave a thread
    Leave(ThreadSelectArgs),
    /// Show how much the files of a channel can take up, or change it (host
    /// admins only)
    Limits(ChannelLimitsArgs),
}

fn parse_limit(input: &str) -> Result<LimitArg, String> {
    LimitArg::parse(input, "none")
}

#[derive(clap::Args, Debug)]
pub struct ChannelLimitsArgs {
    /// The most that the files of the channel and its threads can take up in
    /// total, such as 20GiB, or "none" for no limit, which is the default
    #[clap(long, value_name = "SIZE", value_parser = parse_limit)]
    pub max_total_size: Option<LimitArg>,
    #[clap(flatten)]
    pub channel: TextChannelArgs,
}

#[derive(clap::Args, Debug)]
pub struct ChannelListArgs {
    /// Optional: Filter channels and categories by Server ID
    #[clap(long)]
    pub server_id: Option<ServerId>,
    /// Include channels and categories from all servers you are a member of
    #[clap(short, long)]
    pub all: bool,
    /// The host of host or server
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
#[clap(group(
    clap::ArgGroup::new("ids").args(["server_id", "channel_id", "thread_id"])
))]
pub struct ChannelGetArgs {
    /// The server to select a channel, category, or thread from
    #[clap(long, conflicts_with_all = ["channel_id", "thread_id"])]
    pub server_id: Option<ServerId>,
    /// The ID of the channel or category
    #[clap(long, conflicts_with = "thread_id")]
    pub channel_id: Option<ServerChannelId>,
    /// The ID of the thread
    #[clap(long)]
    pub thread_id: Option<ServerThreadId>,
    /// The host of the server
    #[clap(long, requires = "ids")]
    pub host: Option<String>,
    /// Show the server's title, host, and ID
    #[clap(long)]
    pub show_server: bool,
}

#[derive(clap::Args, Debug)]
pub struct ChannelCreateArgs {
    #[clap(flatten)]
    pub metadata: super::metadata::MetadataArgs,
    /// The title of the channel, category, or thread. Without one, a thread
    /// is shown by the start of its message. A post needs one.
    #[clap(long)]
    pub title: Option<String>,
    /// The description of the channel or category
    #[clap(long, conflicts_with = "thread")]
    pub description: Option<String>,
    /// Skip description cli prompt
    #[clap(long, conflicts_with = "thread")]
    pub no_description: bool,
    /// Create a text channel
    #[clap(long, group = "kind")]
    pub text: bool,
    /// Create a category
    #[clap(long, group = "kind")]
    pub category: bool,
    /// Create a forum, where each post is a thread with a title
    #[clap(long, group = "kind")]
    pub forum: bool,
    /// Create a document, which holds a single text instead of messages
    #[clap(long, group = "kind")]
    pub document: bool,
    /// Create a voice channel, for calls
    #[clap(long, group = "kind")]
    pub voice: bool,
    /// Start a thread from a message, or a post in a forum
    #[clap(long, group = "kind")]
    pub thread: bool,
    /// The parent category ID
    #[clap(long, conflicts_with_all = ["root", "thread"])]
    pub parent_id: Option<ServerChannelId>,
    /// Create at the server root
    #[clap(long, conflicts_with = "thread")]
    pub root: bool,
    /// The ID of the channel to start the thread in
    #[clap(long, requires = "thread", conflicts_with = "server_id")]
    pub channel_id: Option<ServerChannelId>,
    /// The ID of the message to start the thread from
    #[clap(long, requires = "thread")]
    pub message_id: Option<MessageId>,
    /// The body of the thread's first message, or of the post
    #[clap(long, requires = "thread", conflicts_with = "no_body")]
    pub body: Option<String>,
    /// Attach a file to that message. Repeat it to attach several.
    #[clap(
        long,
        requires = "thread",
        conflicts_with = "no_body",
        value_name = "PATH"
    )]
    pub attach: Vec<PathBuf>,
    /// Metadata of that message as a JSON object, or null for none
    #[clap(
        long,
        requires = "thread",
        conflicts_with = "no_body",
        value_name = "JSON",
        value_parser = super::metadata::parse_metadata
    )]
    pub message_metadata: Option<String>,
    /// Start the thread without a first message, or the post without a body
    #[clap(long, requires = "thread")]
    pub no_body: bool,
    /// A UUID that keeps retries from starting the thread or post twice
    #[clap(long, requires = "thread", conflicts_with = "no_body")]
    pub idempotency_key: Option<MessageIdempotencyKey>,
    /// Show the first message or post as sent by the message profile with
    /// this ID (admins only)
    #[clap(long, requires = "thread", conflicts_with = "no_body")]
    pub profile_id: Option<ProfileId>,
    /// Show the first message or post as sent at this time (RFC 3339, admins
    /// only)
    #[clap(
        long,
        requires = "thread",
        conflicts_with = "no_body",
        value_name = "TIME",
        value_parser = super::messages::parse_time
    )]
    pub displayed_time: Option<OffsetDateTime>,
    /// The server ID
    #[clap(long)]
    pub server_id: Option<ServerId>,
    /// The host of the server
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct PostListArgs {
    /// The server to select a forum from
    #[clap(long, conflicts_with = "channel_id")]
    pub server_id: Option<ServerId>,
    /// The ID of the forum
    #[clap(long)]
    pub channel_id: Option<ServerChannelId>,
    /// The host of the server
    #[clap(long)]
    pub host: Option<String>,
    /// Sort by when posts were created, instead of their latest activity
    #[clap(long)]
    pub created: bool,
    /// Oldest first
    #[clap(long)]
    pub ascending: bool,
    /// Posts with unread messages before the others
    #[clap(long)]
    pub unread_first: bool,
    /// Only closed posts
    #[clap(long, conflicts_with = "all")]
    pub closed: bool,
    /// Open and closed posts
    #[clap(long)]
    pub all: bool,
    /// Only posts you've joined
    #[clap(long, conflicts_with = "not_joined")]
    pub joined: bool,
    /// Only posts you haven't joined
    #[clap(long)]
    pub not_joined: bool,
    /// Only posts whose title contains this, ignoring case
    #[clap(long)]
    pub title: Option<String>,
    /// Only posts from users whose username or the name shown for them
    /// contains this, ignoring case. With an @, it searches name@host instead
    /// of the username, so @host finds a host's users.
    #[clap(long)]
    pub creator: Option<String>,
    /// Match --creator only as a whole username, shown name, @host, or
    /// name@host
    #[clap(long, requires = "creator")]
    pub creator_exact: bool,
    /// At most this many posts
    #[clap(long)]
    pub limit: Option<u32>,
    /// Continue after a previous page, from its next cursor's time
    #[clap(long, requires = "after_id", value_parser = parse_time)]
    pub after_time: Option<OffsetDateTime>,
    /// Continue after a previous page, from its next cursor's ID
    #[clap(long, requires = "after_time")]
    pub after_id: Option<ServerThreadId>,
    /// Continue after a previous page with --unread-first, if its next cursor
    /// is at an unread post
    #[clap(long, requires_all = ["unread_first", "after_id"])]
    pub after_unread: bool,
}

fn parse_time(input: &str) -> Result<OffsetDateTime, String> {
    OffsetDateTime::parse(input, &Rfc3339)
        .map_err(|error| format!("Invalid RFC 3339 time {input:?}: {error}"))
}

#[derive(clap::Args, Debug)]
pub struct DocumentArgs {
    /// The server to select a document from
    #[clap(long, conflicts_with = "channel_id")]
    pub server_id: Option<ServerId>,
    /// The ID of the document channel
    #[clap(long)]
    pub channel_id: Option<ServerChannelId>,
    /// The host of the server
    #[clap(long)]
    pub host: Option<String>,
    /// Replace the text with this
    #[clap(long, group = "new_text")]
    pub body: Option<String>,
    /// Replace the text with that of a file, or of the standard input for -
    #[clap(long, value_name = "PATH", group = "new_text")]
    pub body_file: Option<PathBuf>,
    /// Refuse to replace the text if it changed since this time, which is the
    /// `updated_at` of the JSON output
    #[clap(long, value_parser = parse_time, requires = "new_text")]
    pub expected_updated_at: Option<OffsetDateTime>,
}

#[derive(clap::Args, Debug)]
pub struct ChannelDeleteArgs {
    /// The server to select a channel, category, or thread from
    #[clap(long, conflicts_with_all = ["channel_id", "thread_id"])]
    pub server_id: Option<ServerId>,
    /// The ID of the channel or category to delete
    #[clap(long, conflicts_with = "thread_id")]
    pub channel_id: Option<ServerChannelId>,
    /// The ID of the thread to delete
    #[clap(long)]
    pub thread_id: Option<ServerThreadId>,
    /// The host of the server
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct ChannelMoveArgs {
    /// The server to select a channel or category from
    #[clap(long, conflicts_with = "channel_id")]
    pub server_id: Option<ServerId>,
    /// The ID of the channel or category to move
    #[clap(long)]
    pub channel_id: Option<ServerChannelId>,
    /// The new parent category ID
    #[clap(long, conflicts_with = "root")]
    pub parent_id: Option<ServerChannelId>,
    /// Move to the server root
    #[clap(long)]
    pub root: bool,
    /// The new index among its siblings, starting from 0, or -1 for last
    #[clap(long, allow_negative_numbers = true, value_parser = parse_index)]
    pub index: Option<u32>,
    /// The host of the server
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct ThreadSelectArgs {
    /// The server to select a thread from
    #[clap(long, conflicts_with = "thread_id")]
    pub server_id: Option<ServerId>,
    /// The ID of the thread
    #[clap(long)]
    pub thread_id: Option<ServerThreadId>,
    /// The host of the server
    #[clap(long)]
    pub host: Option<String>,
}

/// A channel as `channel list` prints it as JSON, with the threads shown
/// beneath it.
#[derive(Serialize)]
struct ListedChannel<'a> {
    #[serde(flatten)]
    channel: &'a ServerChannel,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    threads: Vec<&'a ServerThread>,
}

pub async fn handle_channel_commands(
    ctx: &mut CliContext<'_>,
    channel_args: &ChannelArgs,
) -> Result<(), CliError> {
    match &channel_args.command {
        ChannelCommands::Edit(edit_args) => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            // Offer only what the flags can edit
            let choices = if edit_args.archive
                || edit_args.reopen
                || edit_args.clear_title
            {
                // Reopening is for archived threads
                ctx.all_threads |= edit_args.reopen;
                Choices::Threads
            } else if edit_args.description.is_some()
                || edit_args.clear_description
            {
                Choices::Channels
            } else {
                Choices::Any
            };
            let original = match get_channel_selection_with_inputs(
                ctx,
                edit_args.channel_id,
                edit_args.thread_id,
                edit_args.server_id,
                edit_args.host.as_deref(),
                choices,
                "--channel-id or --thread-id",
            )
            .await?
            {
                Selection::Channel(channel) => channel,
                Selection::Thread(thread) => {
                    return threads::edit(ctx, &thread, edit_args).await;
                }
            };
            if edit_args.clear_title || edit_args.archive || edit_args.reopen {
                return Err(CliError::InvalidArgument(
                    "Only threads can be archived, reopened, or have their \
                     titles cleared."
                        .into(),
                ));
            }
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let channel_ref = original.to_ref();
            let update = runelink_types::channel::ServerChannelUpdate {
                title: edit_args.title.clone(),
                metadata: edit_args.metadata.patch()?,
                description: if edit_args.clear_description {
                    Some(None)
                } else {
                    edit_args.description.clone().map(Some)
                },
                expected_updated_at: original.updated_at,
            };
            let resource = requests::channels::update(
                ctx.client,
                &api_url,
                &access_token,
                &channel_ref,
                &update,
            )
            .await?;
            ctx.output(&resource, || {
                println!(
                    "Updated channel: {}",
                    channel_label(&resource, ctx.show_ids)
                )
            })?;
        }

        ChannelCommands::List(list_args) => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let target_host = parse_optional_host_input(
                list_args.host.as_deref(),
                ctx.strict_input,
            )?;
            let channels = match (list_args.server_id, list_args.all) {
                (Some(_server_id), true) => {
                    return Err(CliError::InvalidArgument(
                        "Cannot use --all with --server-id.".into(),
                    ));
                }
                (Some(server_id), false) => {
                    let host = match target_host {
                        Some(host) => host,
                        None => ctx.home_host()?.clone(),
                    };
                    requests::channels::fetch_by_server(
                        ctx.client,
                        &api_url,
                        &access_token,
                        &ServerRef::new(host, server_id),
                    )
                    .await?
                }
                (None, true) => {
                    requests::channels::fetch_all(
                        ctx.client,
                        &api_url,
                        &access_token,
                        target_host.as_ref(),
                    )
                    .await?
                }
                (None, false) => {
                    let server = get_server_selection(
                        ctx,
                        ServerSelectionType::MemberOnly,
                        "--server-id or --all",
                    )
                    .await?;
                    requests::channels::fetch_by_server(
                        ctx.client,
                        &api_url,
                        &access_token,
                        &server.to_ref(),
                    )
                    .await?
                }
            };
            let joined = threads::joined_text_channels(ctx).await?;
            let channel_threads =
                threads::fetch_threads(ctx, &channels, joined.as_ref()).await?;
            let tree = channel_tree(&channels, &channel_threads);
            // Threads follow their channels in the tree
            let mut listed: Vec<ListedChannel> = Vec::new();
            for (_, item) in &tree {
                match item {
                    TreeItem::Channel(channel) => listed.push(ListedChannel {
                        channel,
                        threads: Vec::new(),
                    }),
                    TreeItem::Thread(thread) => {
                        if let Some(parent) = listed.last_mut() {
                            parent.threads.push(thread);
                        }
                    }
                }
            }
            ctx.output(&listed, || {
                if channels.is_empty() {
                    println!(
                        "No channels available.\n\
                        For more information, try `rune channel --help`."
                    )
                }
                for (depth, item) in &tree {
                    println!("{}", indented(*depth, item.label(ctx.show_ids)));
                }
            })?;
        }

        ChannelCommands::Get(get_args) => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            let selection = get_channel_selection_with_inputs(
                ctx,
                get_args.channel_id,
                get_args.thread_id,
                get_args.server_id,
                get_args.host.as_deref(),
                Choices::Any,
                "--channel-id, --thread-id, or --server-id",
            )
            .await?;
            let server_ref = match &selection {
                Selection::Channel(channel) => channel.server_ref(),
                Selection::Thread(thread) => thread.server_ref(),
            };
            let server = if get_args.show_server && !ctx.json {
                let api_url = ctx.home_api_url().await?;
                let access_token = ctx.get_access_token().await?;
                Some(
                    requests::servers::fetch_by_id(
                        ctx.client,
                        &api_url,
                        &access_token,
                        &server_ref,
                    )
                    .await?,
                )
            } else {
                None
            };
            let print_server = || {
                if let Some(server) = &server {
                    println!("Server: {}", server.title);
                    println!("Host: {}", server.host);
                    println!("Server ID: {}", server.id);
                }
            };
            let channel = match selection {
                Selection::Channel(channel) => channel,
                Selection::Thread(thread) => {
                    ctx.output(&thread, || {
                        threads::print_thread(&thread, ctx.user_names());
                        print_server();
                    })?;
                    return Ok(());
                }
            };
            ctx.output(&channel, || {
                println!("Title: {}", channel.title);
                if let Some(description) = &channel.description {
                    println!("Description: {description}");
                }
                let kind = match channel.content {
                    ServerChannelContent::Text { .. } => "text",
                    ServerChannelContent::Forum { .. } => "forum",
                    ServerChannelContent::Category => "category",
                    ServerChannelContent::Document => "document",
                    ServerChannelContent::Voice { .. } => "voice",
                };
                println!("Kind: {kind}");
                println!("ID: {}", channel.id);
                if let Some(text_channel_id) = channel.text_channel_id() {
                    println!("Text channel ID: {text_channel_id}");
                }
                if let Some(voice_channel_id) = channel.voice_channel_id() {
                    println!("Voice channel ID: {voice_channel_id}");
                }
                match channel.parent_channel_id {
                    Some(parent_id) => println!("Parent ID: {parent_id}"),
                    None => println!("Parent ID: none (server root)"),
                }
                println!("Position: {}", channel.position);
                if let Some(metadata) = &channel.metadata {
                    println!(
                        "Metadata: {}",
                        serde_json::Value::from(metadata.clone())
                    );
                }
                println!("Created: {}", format_timestamp(channel.created_at));
                println!("Updated: {}", format_timestamp(channel.updated_at));
                print_server();
            })?;
        }

        ChannelCommands::Create(create_args) => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            if create_args.thread {
                return threads::create(ctx, create_args, None).await;
            }
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let server_ref = match create_args.server_id {
                Some(server_id) => ServerRef::new(
                    ctx.resource_host(create_args.host.as_deref())?,
                    server_id,
                ),
                None => get_server_selection(
                    ctx,
                    ServerSelectionType::MemberOnly,
                    "--server-id",
                )
                .await?
                .to_ref(),
            };
            let kind = match (
                create_args.text,
                create_args.category,
                create_args.forum,
                create_args.document,
                create_args.voice,
            ) {
                (true, ..) => ServerChannelKind::Text,
                (_, true, ..) => ServerChannelKind::Category,
                (_, _, true, ..) => ServerChannelKind::Forum,
                (_, _, _, true, _) => ServerChannelKind::Document,
                (.., true) => ServerChannelKind::Voice,
                _ => {
                    // Flags for channels and categories rule out threads
                    let is_channel = create_args.description.is_some()
                        || create_args.no_description
                        || create_args.parent_id.is_some()
                        || create_args.root;
                    let kinds: &[&str] = if is_channel {
                        &["Text", "Voice", "Forum", "Document", "Category"]
                    } else {
                        &[
                            "Text", "Voice", "Forum", "Document", "Category",
                            "Thread",
                        ]
                    };
                    let kind = *select_inline(
                        kinds,
                        "Select type",
                        "--text, --voice, --forum, --document, --category, or --thread",
                        |kind| (*kind).to_string(),
                    )?
                    .ok_or(CliError::Cancellation)?;
                    eprintln!();
                    match kind {
                        "Text" => ServerChannelKind::Text,
                        "Forum" => ServerChannelKind::Forum,
                        "Document" => ServerChannelKind::Document,
                        "Voice" => ServerChannelKind::Voice,
                        "Category" => ServerChannelKind::Category,
                        _ => {
                            return threads::create(
                                ctx,
                                create_args,
                                Some(&server_ref),
                            )
                            .await;
                        }
                    }
                }
            };
            let parent_channel_id =
                match (create_args.parent_id, create_args.root) {
                    (Some(parent_id), _) => Some(parent_id),
                    (None, true) => None,
                    (None, false) => {
                        let channels = requests::channels::fetch_by_server(
                            ctx.client,
                            &api_url,
                            &access_token,
                            &server_ref,
                        )
                        .await?;
                        select_parent(&channels, None, ctx.show_ids)?
                    }
                };
            let kind_label = label(kind);
            let title = unwrap_or_prompt(
                create_args.title.clone(),
                &format!("{kind_label} Title"),
                "--title",
            )?;
            let desc = if create_args.description.is_some() {
                create_args.description.clone()
            } else if create_args.no_description {
                None
            } else {
                read_input(&format!(
                    "{kind_label} Description (leave blank for none):\n> "
                ))?
            };
            let new_channel = NewServerChannel {
                kind,
                title,
                description: desc,
                metadata: create_args.metadata.value()?,
                parent_channel_id,
            };
            let channel = requests::channels::create(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                &new_channel,
            )
            .await?;
            ctx.output(&channel, || {
                println!(
                    "Created {}: {}",
                    label(channel.kind()).to_lowercase(),
                    channel_label(&channel, ctx.show_ids)
                )
            })?;
        }

        ChannelCommands::Posts(list_args) => {
            threads::list_posts(ctx, list_args).await?;
        }

        ChannelCommands::Document(document_args) => {
            document(ctx, document_args).await?;
        }

        ChannelCommands::Delete(delete_args) => {
            let _account = ctx.account.ok_or(CliError::MissingAccount)?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let channel = match get_channel_selection_with_inputs(
                ctx,
                delete_args.channel_id,
                delete_args.thread_id,
                delete_args.server_id,
                delete_args.host.as_deref(),
                Choices::Any,
                "--channel-id or --thread-id",
            )
            .await?
            {
                Selection::Channel(channel) => channel,
                Selection::Thread(thread) => {
                    return threads::delete(ctx, &thread).await;
                }
            };
            requests::channels::delete(
                ctx.client,
                &api_url,
                &access_token,
                &channel.to_ref(),
            )
            .await?;
            ctx.message(format!(
                "Deleted {}: {}",
                label(channel.kind()).to_lowercase(),
                channel_label(&channel, ctx.show_ids)
            ));
        }

        ChannelCommands::Move(move_args) => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            let Selection::Channel(channel) =
                get_channel_selection_with_inputs(
                    ctx,
                    move_args.channel_id,
                    None,
                    move_args.server_id,
                    move_args.host.as_deref(),
                    Choices::Channels,
                    "--channel-id",
                )
                .await?
            else {
                return Err(CliError::InvalidArgument(
                    "Threads stay beneath their channels.".into(),
                ));
            };
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let parent_channel_id = match (move_args.parent_id, move_args.root)
            {
                (Some(parent_id), _) => Some(parent_id),
                (None, true) => None,
                (None, false) => {
                    let channels = requests::channels::fetch_by_server(
                        ctx.client,
                        &api_url,
                        &access_token,
                        &channel.server_ref(),
                    )
                    .await?;
                    select_parent(&channels, Some(channel.id), ctx.show_ids)?
                }
            };
            let index = match move_args.index {
                Some(index) => index,
                None => {
                    read_input("Index among siblings (defaults to last): ")?
                        .map_or(Ok(u32::MAX), |input| parse_index(&input))
                        .map_err(CliError::InvalidArgument)?
                }
            };
            let changed = requests::channels::move_channel(
                ctx.client,
                &api_url,
                &access_token,
                &channel.to_ref(),
                &ServerChannelMove {
                    parent_channel_id,
                    index,
                },
            )
            .await?;
            ctx.output(&changed, || {
                if changed.is_empty() {
                    println!(
                        "{} already in place: {}",
                        label(channel.kind()),
                        channel_label(&channel, ctx.show_ids)
                    );
                } else {
                    println!(
                        "Moved {}: {}",
                        label(channel.kind()).to_lowercase(),
                        channel_label(&channel, ctx.show_ids)
                    );
                }
            })?;
        }

        ChannelCommands::Join(join_args) => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            // Joining is for threads you aren't in
            ctx.all_threads = true;
            let thread = select_thread(ctx, join_args).await?;
            threads::join(ctx, &thread).await?;
        }

        ChannelCommands::Limits(args) => {
            let text_channel = resolve_text_channel(ctx, &args.channel).await?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let limits = match args.max_total_size {
                None => {
                    requests::assets::fetch_store_limits(
                        ctx.client,
                        &api_url,
                        &access_token,
                        &text_channel,
                    )
                    .await?
                }
                Some(limit) => {
                    requests::assets::update_store_limits(
                        ctx.client,
                        &api_url,
                        &access_token,
                        &text_channel,
                        &AssetStoreLimitsUpdate {
                            total_size: Some(limit.0),
                        },
                    )
                    .await?
                }
            };
            ctx.output(&limits, || {
                println!(
                    "Limit: {}",
                    limits.total_size.map_or("none".into(), format_size)
                );
                println!("Used: {}", format_size(limits.used_bytes));
            })?;
        }

        ChannelCommands::Leave(leave_args) => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            match leave_args.thread_id {
                Some(thread_id) => {
                    let thread_ref = ServerThreadRef::new(
                        ctx.resource_host(leave_args.host.as_deref())?,
                        thread_id,
                    );
                    let label = ctx.show_ids.own(thread_id);
                    threads::leave(ctx, &thread_ref, label).await?;
                }
                None => {
                    let thread = select_thread(ctx, leave_args).await?;
                    let label = threads::thread_label(&thread, ctx.show_ids);
                    threads::leave(ctx, &thread.to_ref(), Some(label)).await?;
                }
            }
        }
    };
    Ok(())
}

/// Show a document, or replace its text.
async fn document(
    ctx: &mut CliContext<'_>,
    args: &DocumentArgs,
) -> Result<(), CliError> {
    ctx.account.ok_or(CliError::MissingAccount)?;
    let Selection::Channel(channel) = get_channel_selection_with_inputs(
        ctx,
        args.channel_id,
        None,
        args.server_id,
        args.host.as_deref(),
        Choices::Documents,
        "--channel-id",
    )
    .await?
    else {
        return Err(CliError::InvalidArgument("Choose a document.".into()));
    };
    if !channel.is_document() {
        return Err(CliError::InvalidArgument("That isn't a document.".into()));
    }
    let body = match &args.body_file {
        Some(path) if path.as_os_str() == "-" => {
            Some(std::io::read_to_string(std::io::stdin())?)
        }
        Some(path) => Some(std::fs::read_to_string(path)?),
        None => args.body.clone(),
    };
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let document = requests::channels::fetch_document(
        ctx.client,
        &api_url,
        &access_token,
        &channel.to_ref(),
    )
    .await?;
    let Some(body) = body else {
        // Files end with a newline already, which another one would add to
        let body = document.body.strip_suffix('\n');
        return ctx.output(&document, || {
            println!("{}", body.unwrap_or(&document.body));
        });
    };
    let document = requests::channels::update_document(
        ctx.client,
        &api_url,
        &access_token,
        &channel.to_ref(),
        &DocumentUpdate {
            expected_updated_at: args
                .expected_updated_at
                .unwrap_or(document.updated_at),
            body,
        },
    )
    .await?;
    ctx.output(&document, || {
        println!(
            "Updated document: {}",
            channel_label(&channel, ctx.show_ids)
        )
    })
}

async fn select_thread(
    ctx: &mut CliContext<'_>,
    args: &ThreadSelectArgs,
) -> Result<ServerThread, CliError> {
    match get_channel_selection_with_inputs(
        ctx,
        None,
        args.thread_id,
        args.server_id,
        args.host.as_deref(),
        Choices::Threads,
        "--thread-id",
    )
    .await?
    {
        Selection::Thread(thread) => Ok(*thread),
        Selection::Channel(_) => {
            Err(CliError::InvalidArgument("Choose a thread.".into()))
        }
    }
}

#[derive(clap::Args, Debug)]
pub struct ChannelEditArgs {
    #[clap(flatten)]
    pub metadata: super::metadata::MetadataEditArgs,
    /// The server to select a channel, category, or thread from
    #[clap(long, conflicts_with_all = ["channel_id", "thread_id"])]
    pub server_id: Option<ServerId>,
    /// The ID of the channel or category
    #[clap(long, conflicts_with = "thread_id")]
    pub channel_id: Option<ServerChannelId>,
    /// The ID of the thread
    #[clap(long)]
    pub thread_id: Option<ServerThreadId>,
    #[clap(long)]
    pub host: Option<String>,
    /// New title
    #[clap(long, conflicts_with = "clear_title")]
    pub title: Option<String>,
    /// Remove a thread's title, showing it by the start of its message
    #[clap(long, conflicts_with = "channel_id")]
    pub clear_title: bool,
    /// New description
    #[clap(
        long,
        conflicts_with_all = ["clear_description", "thread_id"]
    )]
    pub description: Option<String>,
    /// Remove the description
    #[clap(long, conflicts_with = "thread_id")]
    pub clear_description: bool,
    /// Archive a thread, or close a post, until it is reopened or gets a new
    /// message
    #[clap(long, conflicts_with_all = ["reopen", "channel_id"])]
    pub archive: bool,
    /// Reopen an archived thread or closed post
    #[clap(long, conflicts_with = "channel_id")]
    pub reopen: bool,
}
