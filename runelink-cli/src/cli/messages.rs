use std::path::PathBuf;

use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use unicode_segmentation::UnicodeSegmentation;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

use runelink_client::requests;
use runelink_types::{
    asset::{AssetId, AssetUrls, WithAssetUrls},
    channel::{ServerChannel, ServerChannelId, TextChannelId, TextChannelRef},
    dm_channel::DmChannelId,
    message::{
        Message, MessageContent, MessageId, MessageIdempotencyKey,
        MessagePageCursor, MessagePagePosition, MessagePageQuery, MessageRef,
        MessageReplyPreview, MessageUpdate, NewMessage,
    },
    profile::{Profile, ProfileId},
    reaction::{ReactionCount, ReactionUsersQuery},
    server::ServerId,
    thread::{ServerThreadId, ServerThreadRef},
    user::{User, UserRef},
};

use crate::{
    error::CliError,
    util::{ShowIds, UserNames, channel_label, format_timestamp, list_label},
};

use super::{
    attachments::{
        self, Uploads, attachment_label, body_or_prompt,
        check_attachment_count, check_not_empty,
    },
    context::CliContext,
    read_states::MarkReadArgs,
    select::{
        Choices, Selection, ServerOrDms, get_channel_selection,
        get_channel_selection_with_inputs, get_server_or_dms_selection,
    },
};

#[derive(clap::Args, Debug)]
pub struct MessageArgs {
    #[clap(subcommand)]
    pub command: MessageCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum MessageCommands {
    /// Edit an existing message
    Edit(MessageEditArgs),
    /// List the newest messages in a text channel, or those before, after, or
    /// around a message or time
    List(MessageListArgs),
    /// Get a message by ID
    Get(MessageGetArgs),
    /// Send a message
    Send(MessageSendArgs),
    /// Download a message's attachments
    Download(MessageDownloadArgs),
    /// Delete a message
    Delete(MessageDeleteArgs),
    /// React to a message with an emoji
    React(MessageReactArgs),
    /// List who reacted to a message with an emoji
    Reactions(MessageReactionsArgs),
    /// Mark a message and everything before it read (also `read-state set`)
    MarkRead(MarkReadArgs),
    /// Manage the profiles that admins can show messages as sent by
    Profile(super::profiles::ProfileArgs),
}

#[derive(clap::Args, Debug)]
pub struct MessageListArgs {
    /// Include deleted messages. Without it, replies may refer to deleted
    /// messages that are left out.
    #[clap(long)]
    pub include_deleted: bool,
    /// List only messages before the message with this ID, to page back
    /// through the channel
    #[clap(long, group = "cursor", value_name = "MESSAGE_ID")]
    pub before: Option<MessageId>,
    /// List only messages after the message with this ID, to page forward
    /// through the channel
    #[clap(long, group = "cursor", value_name = "MESSAGE_ID")]
    pub after: Option<MessageId>,
    /// List the message with this ID and the messages around it, half before
    /// and half after
    #[clap(long, group = "cursor", value_name = "MESSAGE_ID")]
    pub around: Option<MessageId>,
    /// List only messages sent before this time (RFC 3339, such as
    /// 2026-12-01T09:00:00Z)
    #[clap(long, group = "cursor", value_name = "TIME", value_parser = parse_time)]
    pub before_time: Option<OffsetDateTime>,
    /// List only messages sent at or after this time (RFC 3339)
    #[clap(long, group = "cursor", value_name = "TIME", value_parser = parse_time)]
    pub after_time: Option<OffsetDateTime>,
    /// List the messages around this time, half before and half after (RFC
    /// 3339)
    #[clap(long, group = "cursor", value_name = "TIME", value_parser = parse_time)]
    pub around_time: Option<OffsetDateTime>,
    /// The most messages to list, including deleted messages that are left
    /// out. Without it, the host picks how many.
    #[clap(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub limit: Option<u32>,
    /// List up to 100 messages at once, or fewer if the host's maximum is
    /// lower
    #[clap(long, conflicts_with = "limit")]
    pub more: bool,
    #[clap(flatten)]
    pub channel: TextChannelArgs,
}

impl MessageListArgs {
    /// The cursor flag given, which clap allows at most one of
    fn cursor(&self) -> Option<MessagePageCursor> {
        use MessagePageCursor::*;
        use MessagePagePosition::*;
        [
            self.before.map(|id| Before(Message(id))),
            self.after.map(|id| After(Message(id))),
            self.around.map(|id| Around(Message(id))),
            self.before_time.map(|time| Before(Time(time))),
            self.after_time.map(|time| After(Time(time))),
            self.around_time.map(|time| Around(Time(time))),
        ]
        .into_iter()
        .flatten()
        .next()
    }
}

pub(super) fn parse_time(value: &str) -> Result<OffsetDateTime, String> {
    OffsetDateTime::parse(value, &Rfc3339).map_err(|_| {
        "expected an RFC 3339 time, such as 2026-12-01T09:00:00Z".into()
    })
}

#[derive(clap::Args, Debug)]
pub struct MessageGetArgs {
    /// The ID of the message to fetch
    #[clap(long)]
    pub message_id: MessageId,
    /// The host of the message
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct MessageSendArgs {
    #[clap(flatten)]
    pub metadata: super::metadata::MetadataArgs,
    /// The ID of the message to reply to, within the same text channel
    #[clap(long, value_name = "MESSAGE_ID")]
    pub reply_to: Option<MessageId>,
    /// The body of the message, which is optional with attachments
    #[clap(long)]
    pub body: Option<String>,
    /// Send the message without a body, even if that leaves it empty
    #[clap(long, conflicts_with = "body")]
    pub no_body: bool,
    /// Attach a file to the message. Repeat it to attach several.
    #[clap(long, value_name = "PATH")]
    pub attach: Vec<PathBuf>,
    /// A UUID that keeps retries from sending the message twice
    #[clap(long)]
    pub idempotency_key: Option<MessageIdempotencyKey>,
    /// Show the message as sent by the message profile with this ID (admins
    /// only)
    #[clap(long)]
    pub profile_id: Option<ProfileId>,
    /// Show the message as sent at this time (RFC 3339, admins only). It
    /// still comes after older messages.
    #[clap(long, value_name = "TIME", value_parser = parse_time)]
    pub displayed_time: Option<OffsetDateTime>,
    /// Mark the message and everything before it read (the default)
    #[clap(long, conflicts_with = "no_mark_read")]
    pub mark_read: bool,
    /// Leave your read position where it is
    #[clap(long)]
    pub no_mark_read: bool,
    #[clap(flatten)]
    pub channel: TextChannelArgs,
}

#[derive(clap::Args, Debug)]
pub struct MessageDownloadArgs {
    /// The ID of the message
    #[clap(long)]
    pub message_id: MessageId,
    /// The host of the message
    #[clap(long)]
    pub host: Option<String>,
    /// Download only the attachment with this ID
    #[clap(long)]
    pub asset_id: Option<AssetId>,
    /// The directory to save files in
    #[clap(long, value_name = "PATH", default_value = ".")]
    pub dir: PathBuf,
}

/// The text channel to list or send messages in. Prompts for a channel when
/// no ID is given, first choosing between direct messages and the servers.
#[derive(clap::Args, Debug)]
#[clap(group(
    clap::ArgGroup::new("ids")
        .args([
            "server_id", "dm_channel_id", "channel_id", "thread_id",
            "text_channel_id",
        ])
        .multiple(true)
))]
pub struct TextChannelArgs {
    /// Select a DM channel, skipping the choice between DMs and servers
    #[clap(
        long,
        conflicts_with_all = [
            "server", "server_id", "channel_id", "thread_id",
            "text_channel_id",
        ]
    )]
    pub dm: bool,
    /// Select a server's channel, skipping the choice between DMs and servers
    #[clap(long, conflicts_with = "dm_channel_id")]
    pub server: bool,
    /// The server to select a channel from
    #[clap(long, conflicts_with_all = ["channel_id", "text_channel_id"])]
    pub server_id: Option<ServerId>,
    /// The ID of a DM channel
    #[clap(
        long,
        conflicts_with_all = [
            "server_id", "channel_id", "thread_id", "text_channel_id",
        ]
    )]
    pub dm_channel_id: Option<DmChannelId>,
    /// The ID of the channel
    #[clap(long, conflicts_with_all = ["thread_id", "text_channel_id"])]
    pub channel_id: Option<ServerChannelId>,
    /// The ID of a thread. Sending a message in a thread joins it.
    #[clap(
        long,
        conflicts_with_all = ["server", "server_id", "text_channel_id"]
    )]
    pub thread_id: Option<ServerThreadId>,
    /// The ID of the underlying text channel
    #[clap(long)]
    pub text_channel_id: Option<TextChannelId>,
    /// The host of the server, thread, or DM channel
    #[clap(long, requires = "ids")]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct MessageDeleteArgs {
    /// The ID of the message to delete
    #[clap(long)]
    pub message_id: MessageId,
    /// The host of the message
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct MessageReactArgs {
    /// The ID of the message
    #[clap(long)]
    pub message_id: MessageId,
    /// The host of the message
    #[clap(long)]
    pub host: Option<String>,
    /// One Unicode emoji
    #[clap(long)]
    pub emoji: String,
    /// Take the reaction back
    #[clap(long)]
    pub remove: bool,
}

#[derive(clap::Args, Debug)]
pub struct MessageReactionsArgs {
    /// The ID of the message
    #[clap(long)]
    pub message_id: MessageId,
    /// The host of the message
    #[clap(long)]
    pub host: Option<String>,
    /// The emoji, as `messages get` shows it
    #[clap(long)]
    pub emoji: String,
    /// List only users after this one, to page through them
    #[clap(long, value_name = "NAME@HOST")]
    pub after: Option<UserRef>,
    /// The most users to list. Without it, the host picks how many.
    #[clap(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub limit: Option<u32>,
}

pub async fn handle_message_commands(
    ctx: &mut CliContext<'_>,
    message_args: &MessageArgs,
) -> Result<(), CliError> {
    match &message_args.command {
        MessageCommands::Edit(edit_args) => {
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let message_ref = MessageRef::new(
                ctx.resource_host(edit_args.host.as_deref())?,
                edit_args.message_id,
            );
            let original = requests::messages::fetch_by_id(
                ctx.client,
                &api_url,
                &access_token,
                &message_ref,
            )
            .await?
            .content;
            let removed = &edit_args.remove_attachment;
            let mut asset_ids: Vec<_> =
                original.attachments.iter().map(|asset| asset.id).collect();
            if let Some(id) = removed.iter().find(|id| !asset_ids.contains(id))
            {
                return Err(CliError::NotFound(format!(
                    "The message has no attachment {id}."
                )));
            }
            asset_ids.retain(|id| !removed.contains(id));
            let attachment_count = asset_ids.len() + edit_args.attach.len();
            check_attachment_count(attachment_count)?;
            let body = match edit_args.no_body {
                true => Some(String::new()),
                false => edit_args.body.clone(),
            };
            let metadata = edit_args.metadata.patch()?;
            if !edit_args.no_body {
                check_not_empty(
                    body.as_deref()
                        .or(original.content.body())
                        .unwrap_or_default(),
                    attachment_count,
                    metadata.as_ref().unwrap_or(&original.metadata).as_ref(),
                )?;
            }
            let text_channel = TextChannelRef::new(
                original.host.clone(),
                original.text_channel_id,
            );
            let uploads =
                Uploads::upload(ctx, &text_channel, &edit_args.attach).await?;
            asset_ids.extend(&uploads.asset_ids);
            let update = MessageUpdate {
                body,
                metadata,
                attachments: (!edit_args.attach.is_empty()
                    || !removed.is_empty())
                .then_some(asset_ids),
                expected_updated_at: original.updated_at,
            };
            // Uploading may have outlasted the access token
            let access_token = ctx.get_access_token().await?;
            let result = requests::messages::update(
                ctx.client,
                &api_url,
                &access_token,
                &message_ref,
                &update,
            )
            .await;
            let resource = uploads
                .keep_attached(ctx, result, |message| Some(message))
                .await?;
            ctx.output(&resource, || {
                print_message(
                    "Updated message",
                    resource.content.body().unwrap_or_default(),
                    &resource,
                    ctx.show_ids,
                );
            })?;
        }

        MessageCommands::List(list_args) => {
            let show_ids = ctx.show_ids;
            ctx.account.ok_or(CliError::MissingAccount)?;
            let text_channel =
                resolve_text_channel(ctx, &list_args.channel).await?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let WithAssetUrls {
                content: page,
                urls,
            } = requests::messages::fetch_by_text_channel(
                ctx.client,
                &api_url,
                &access_token,
                &text_channel,
                MessagePageQuery {
                    cursor: list_args.cursor(),
                    limit: list_args.more.then_some(100).or(list_args.limit),
                },
            )
            .await?;
            let messages = &page.messages;
            // Oldest first, as people read them
            let shown: Vec<_> = messages
                .iter()
                .rev()
                .filter(|message| {
                    list_args.include_deleted
                        || message.content.body().is_some()
                })
                .collect();
            // The oldest and newest messages continue the list, even if
            // they're deleted and left out.
            let next_before = messages
                .last()
                .filter(|_| page.has_more_before)
                .map(|message| message.id);
            let next_after = messages
                .first()
                .filter(|_| page.has_more_after)
                .map(|message| message.id);
            let output = MessageListOutput {
                messages: &shown,
                has_more_before: page.has_more_before,
                has_more_after: page.has_more_after,
                next_before,
                next_after,
                urls,
            };
            ctx.output(&output, || {
                if let Some(next_before) = next_before {
                    println!("Older messages: --before {next_before}");
                }
                let width = crossterm::terminal::size()
                    .ok()
                    .map(|(columns, _)| usize::from(columns))
                    .filter(|columns| *columns > 0)
                    .unwrap_or(80);
                for message in &shown {
                    if let Some(reply_to) = message.reply_to {
                        println!(
                            "{}",
                            reply_preview(
                                reply_to,
                                message.reply_preview.as_ref(),
                                width,
                                show_ids,
                                ctx.user_names(),
                            )
                        );
                    }
                    let body =
                        message.content.body().unwrap_or("[Message deleted]");
                    println!(
                        "{}: {body}",
                        author_label(
                            message.author.as_ref(),
                            message.profile.as_ref(),
                            message.id,
                            show_ids,
                            ctx.user_names()
                        )
                    );
                    for asset in &message.attachments {
                        println!("  {}", attachment_label(asset, show_ids));
                    }
                    if let Some(reactions) = reactions_label(message) {
                        println!("  {reactions}");
                    }
                }
                if let Some(next_after) = next_after {
                    println!("Newer messages: --after {next_after}");
                }
            })?;
        }

        MessageCommands::Get(get_args) => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let message_ref = MessageRef::new(
                ctx.resource_host(get_args.host.as_deref())?,
                get_args.message_id,
            );
            let message = requests::messages::fetch_by_id(
                ctx.client,
                &api_url,
                &access_token,
                &message_ref,
            )
            .await?;
            ctx.output(&message, || {
                let message = &message.content;
                match &message.author {
                    Some(author) => {
                        println!("Author: {}", ctx.user_names().full(author));
                    }
                    None => println!("Author: {DELETED_USER}"),
                }
                if let Some(profile) = &message.profile {
                    println!(
                        "Shown as: {}",
                        list_label(
                            profile.display_name.as_deref().unwrap_or_default(),
                            Some(profile.id.to_string()),
                        )
                    );
                }
                println!("ID: {}", message.id);
                if let Some(reply_to) = message.reply_to {
                    println!("Reply to: {reply_to}");
                }
                println!("Text channel ID: {}", message.text_channel_id);
                println!("Sent: {}", format_timestamp(message.created_at));
                if let Some(displayed) = message.displayed_created_at {
                    println!("Shown as sent: {}", format_timestamp(displayed));
                }
                if let Some(edited_at) = message.edited_at {
                    println!("Edited: {}", format_timestamp(edited_at));
                }
                match message.content {
                    MessageContent::Deleted { deleted_at, .. } => {
                        // Deleting sets the update time too
                        println!("Deleted: {}", format_timestamp(deleted_at));
                    }
                    // Shown only when it differs, so it doesn't look edited
                    MessageContent::Active { .. }
                        if message.updated_at != message.created_at =>
                    {
                        println!(
                            "Updated: {}",
                            format_timestamp(message.updated_at)
                        );
                    }
                    MessageContent::Active { .. } => {}
                }
                if let Some(metadata) = &message.metadata {
                    println!(
                        "Metadata: {}",
                        serde_json::Value::from(metadata.clone())
                    );
                }
                if let Some(body) =
                    message.content.body().filter(|body| !body.is_empty())
                {
                    println!("Body: \"\"\"\n{body}\n\"\"\"");
                }
                for asset in &message.attachments {
                    println!("{}", attachment_label(asset, ShowIds::Ids));
                }
                if let Some(reactions) = reactions_label(message) {
                    println!("{reactions}");
                }
            })?;
        }

        MessageCommands::Send(send_args) => {
            let account = ctx.account.ok_or(CliError::MissingAccount)?;
            let text_channel =
                resolve_text_channel(ctx, &send_args.channel).await?;
            let metadata = send_args.metadata.value()?;
            let body = body_or_prompt(
                &send_args.body,
                send_args.no_body,
                &send_args.attach,
                metadata.as_ref(),
                "Message",
            )?;
            let uploads =
                Uploads::upload(ctx, &text_channel, &send_args.attach).await?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let new_message = NewMessage {
                author: account.user_ref.clone(),
                body,
                reply_to: send_args.reply_to,
                metadata,
                attachments: uploads.asset_ids.clone(),
                idempotency_key: send_args.idempotency_key,
                profile_id: send_args.profile_id,
                displayed_created_at: send_args.displayed_time,
            };
            let result = requests::messages::create(
                ctx.client,
                &api_url,
                &access_token,
                &text_channel,
                &new_message,
                !send_args.no_mark_read,
            )
            .await;
            let message = uploads
                .keep_attached(ctx, result, |message| Some(message))
                .await?;
            ctx.output(&message, || {
                print_message(
                    "Sent message",
                    &new_message.body,
                    &message,
                    ctx.show_ids,
                );
            })?;
        }

        MessageCommands::Download(args) => {
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let message_ref = MessageRef::new(
                ctx.resource_host(args.host.as_deref())?,
                args.message_id,
            );
            let message = requests::messages::fetch_by_id(
                ctx.client,
                &api_url,
                &access_token,
                &message_ref,
            )
            .await?
            .content;
            let assets: Vec<_> = message
                .attachments
                .into_iter()
                .filter(|asset| args.asset_id.is_none_or(|id| id == asset.id))
                .collect();
            if assets.is_empty() {
                return Err(CliError::NotFound(match args.asset_id {
                    Some(id) => format!("The message has no attachment {id}."),
                    None => "The message has no attachments.".into(),
                }));
            }
            let downloads =
                attachments::download(ctx, &message.host, assets, &args.dir)
                    .await?;
            ctx.output(&downloads, || {
                for download in &downloads {
                    println!("Downloaded {}", download.path.display());
                }
            })?;
        }

        MessageCommands::Delete(delete_args) => {
            // TODO: Interactive message selection
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let message_ref = MessageRef::new(
                ctx.resource_host(delete_args.host.as_deref())?,
                delete_args.message_id,
            );
            requests::messages::delete(
                ctx.client,
                &api_url,
                &access_token,
                &message_ref,
            )
            .await?;
            ctx.message(list_label(
                "Deleted message",
                ctx.show_ids.own(delete_args.message_id),
            ));
        }

        MessageCommands::React(args) => {
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let message_ref = MessageRef::new(
                ctx.resource_host(args.host.as_deref())?,
                args.message_id,
            );
            requests::reactions::set(
                ctx.client,
                &api_url,
                &access_token,
                &message_ref,
                &args.emoji,
                !args.remove,
            )
            .await?;
            let action = if args.remove {
                "Removed"
            } else {
                "Reacted with"
            };
            ctx.message(format!("{action} {}", args.emoji));
        }

        MessageCommands::Reactions(args) => {
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let message_ref = MessageRef::new(
                ctx.resource_host(args.host.as_deref())?,
                args.message_id,
            );
            let page = requests::reactions::fetch_users(
                ctx.client,
                &api_url,
                &access_token,
                &message_ref,
                &args.emoji,
                &ReactionUsersQuery {
                    after: args.after.clone(),
                    limit: args.limit,
                },
            )
            .await?;
            ctx.output(&page, || {
                if page.users.is_empty() {
                    println!(
                        "No {}reactions.",
                        if args.after.is_some() { "more " } else { "" }
                    );
                }
                for user in &page.users {
                    println!("{}", ctx.user_names().full(user));
                }
                if let Some(next) = &page.next {
                    println!("More users: --after {next}");
                }
            })?;
        }

        MessageCommands::MarkRead(mark_args) => {
            super::read_states::mark_read(ctx, mark_args).await?;
        }

        MessageCommands::Profile(profile_args) => {
            super::profiles::handle_profile_commands(ctx, profile_args).await?;
        }
    };
    Ok(())
}

/// The reactions to a message, if it has any.
fn reactions_label(message: &Message) -> Option<String> {
    let reactions = message.reactions.as_ref()?;
    let counts: Vec<_> = reactions
        .counts
        .iter()
        .map(|ReactionCount { emoji, count }| {
            let own = if reactions.own.contains(emoji) {
                " (you)"
            } else {
                ""
            };
            format!("{emoji} {count}{own}")
        })
        .collect();
    (!counts.is_empty()).then(|| format!("Reactions: {}", counts.join(", ")))
}

/// Say what was done to a message, with its body if it has one.
pub(super) fn print_message(
    action: &str,
    body: &str,
    message: &Message,
    show_ids: ShowIds,
) {
    let label = list_label(action, show_ids.own(message.id));
    if body.is_empty() {
        println!("{label}");
    } else {
        println!("{label}: {body}");
    }
    for asset in &message.attachments {
        println!("  {}", attachment_label(asset, show_ids));
    }
}

// Resolve the text channel, prompting for whatever is missing
pub(super) async fn resolve_text_channel(
    ctx: &mut CliContext<'_>,
    args: &TextChannelArgs,
) -> Result<TextChannelRef, CliError> {
    if let Some(text_channel_id) = args.text_channel_id {
        let host = ctx.resource_host(args.host.as_deref())?;
        return Ok(TextChannelRef::new(host, text_channel_id));
    }
    if let Some(thread_id) = args.thread_id {
        let host = ctx.resource_host(args.host.as_deref())?;
        let thread_ref = ServerThreadRef::new(host, thread_id);
        let thread = super::threads::fetch_thread(ctx, &thread_ref).await?;
        return Ok(thread.text_channel_ref());
    }
    if args.dm_channel_id.is_some() || args.dm {
        return super::dms::resolve_text_channel(
            ctx,
            args.dm_channel_id,
            args.host.as_deref(),
        )
        .await;
    }
    let flags = "--channel-id, --thread-id, or --text-channel-id";
    let all_flags =
        "--dm-channel-id, --channel-id, --thread-id, or --text-channel-id";
    let selection = if args.server
        || args.channel_id.is_some()
        || args.server_id.is_some()
    {
        get_channel_selection_with_inputs(
            ctx,
            args.channel_id,
            None,
            args.server_id,
            args.host.as_deref(),
            Choices::Text,
            flags,
        )
        .await?
    } else {
        match get_server_or_dms_selection(ctx, all_flags).await? {
            ServerOrDms::Dms => {
                return super::dms::resolve_text_channel(ctx, None, None).await;
            }
            ServerOrDms::Server(server) => {
                get_channel_selection(
                    ctx,
                    &server.to_ref(),
                    Choices::Text,
                    flags,
                )
                .await?
            }
        }
    };
    let channel = match selection {
        Selection::Thread(thread) => return Ok(thread.text_channel_ref()),
        Selection::Channel(channel) => channel,
    };
    text_channel_of(&channel, ctx.show_ids)
}

/// The text channel that a server channel's messages are in.
pub(super) fn text_channel_of(
    channel: &ServerChannel,
    show_ids: ShowIds,
) -> Result<TextChannelRef, CliError> {
    channel.text_channel_ref().ok_or_else(|| {
        CliError::InvalidArgument(format!(
            "{} is not a text channel.",
            channel_label(channel, show_ids)
        ))
    })
}

/// The author of a message whose author was deleted, which clears it.
const DELETED_USER: &str = "[deleted user]";

/// The author of a message, labeled with the message's ID.
fn author_label(
    author: Option<&User>,
    profile: Option<&Profile>,
    message_id: MessageId,
    show_ids: ShowIds,
    user_names: UserNames,
) -> String {
    let name = match (author, profile) {
        (Some(author), Some(profile)) => {
            user_names.shown_as(profile, user_names.username(&author.as_ref()))
        }
        (Some(author), None) => user_names.name(author),
        (None, Some(profile)) => {
            user_names.shown_as(profile, DELETED_USER.into())
        }
        (None, None) => DELETED_USER.into(),
    };
    list_label(name, show_ids.own(message_id))
}

#[derive(serde::Serialize)]
struct MessageListOutput<'a> {
    /// Oldest first.
    messages: &'a [&'a Message],
    has_more_before: bool,
    has_more_after: bool,
    /// The `--before` value that lists older messages.
    next_before: Option<MessageId>,
    /// The `--after` value that lists newer messages.
    next_after: Option<MessageId>,
    #[serde(flatten)]
    urls: AssetUrls,
}

/// A preview of the `reply_to` message, if its host sent one.
fn reply_preview(
    reply_to: MessageId,
    preview: Option<&MessageReplyPreview>,
    columns: usize,
    show_ids: ShowIds,
    user_names: UserNames,
) -> String {
    let (prefix, preview) = match preview {
        Some(preview) => match preview.content.body() {
            Some("") => (
                format!(
                    "  ┌─ {}: ",
                    author_label(
                        preview.author.as_ref(),
                        preview.profile.as_ref(),
                        reply_to,
                        show_ids,
                        user_names
                    )
                ),
                "Attachment".into(),
            ),
            Some(body) => {
                let (first_line, more_lines) = body
                    .split_once(['\r', '\n'])
                    .map_or((body, false), |(first, _)| (first, true));
                // Keep tabs and other controls from changing the preview layout.
                let first_line = first_line.replace(char::is_control, " ");
                (
                    format!(
                        "  ┌─ {}: ",
                        author_label(
                            preview.author.as_ref(),
                            preview.profile.as_ref(),
                            reply_to,
                            show_ids,
                            user_names
                        )
                    ),
                    format!(
                        "{first_line}{}",
                        if more_lines { " ..." } else { "" }
                    ),
                )
            }
            None => ("  ┌─ ".into(), "Original message was deleted".into()),
        },
        None => (
            "  ┌─ ".into(),
            match show_ids.own(reply_to) {
                Some(id) => format!("Original message [{id}] unavailable"),
                None => "Original message unavailable".into(),
            },
        ),
    };
    let prefix_width = prefix.graphemes(true).map(preview_grapheme_width).sum();
    // Preserve the label and a complete ellipsis even in a narrower terminal.
    let text_columns = columns.saturating_sub(prefix_width).max(3);
    format!("{prefix}{}", truncate_preview(&preview, text_columns))
}

fn truncate_preview(preview: &str, columns: usize) -> String {
    if preview
        .graphemes(true)
        .map(preview_grapheme_width)
        .sum::<usize>()
        <= columns
    {
        return preview.into();
    }
    if columns < 3 {
        return ".".repeat(columns);
    }
    let mut result = String::new();
    let mut width = 0;
    for grapheme in preview.graphemes(true) {
        let next_width = preview_grapheme_width(grapheme);
        if width + next_width > columns - 3 {
            break;
        }
        result.push_str(grapheme);
        width += next_width;
    }
    format!("{}...", result.trim_end())
}

// Some terminals render joined emoji as separate glyphs. Reserve enough
// columns for either rendering, while still keeping the entire grapheme intact.
fn preview_grapheme_width(grapheme: &str) -> usize {
    let separate_width = grapheme
        .chars()
        .map(|character| character.width().unwrap_or(0))
        .sum();
    grapheme.width().max(separate_width)
}

#[derive(clap::Args, Debug)]
pub struct MessageEditArgs {
    #[clap(flatten)]
    pub metadata: super::metadata::MetadataEditArgs,
    /// The ID of the message to edit
    #[clap(long)]
    pub message_id: MessageId,
    /// The host of the message
    #[clap(long)]
    pub host: Option<String>,
    /// Replacement message text
    #[clap(long)]
    pub body: Option<String>,
    /// Remove the message's text, even if that leaves it empty
    #[clap(long, conflicts_with = "body")]
    pub no_body: bool,
    /// Attach a file after the message's other attachments. Repeat it to
    /// attach several.
    #[clap(long, value_name = "PATH")]
    pub attach: Vec<PathBuf>,
    /// Remove the attachment with this ID. Repeat it to remove several.
    #[clap(long, value_name = "ASSET_ID")]
    pub remove_attachment: Vec<AssetId>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use runelink_types::{
        message::MessageContent,
        user::{User, UserRole},
    };
    use time::OffsetDateTime;

    fn original(body: &str) -> MessageReplyPreview {
        let host = runelink_types::host::Host::parse("localhost").unwrap();
        MessageReplyPreview {
            author: Some(User {
                name: "mandar".into(),
                host,
                display_name: None,
                role: UserRole::User,
                created_at: OffsetDateTime::UNIX_EPOCH,
                updated_at: OffsetDateTime::UNIX_EPOCH,
                synced_at: None,
            }),
            profile: None,
            content: MessageContent::Active {
                body: body.into(),
                deleted_at: (),
            },
        }
    }

    #[test]
    fn preview_includes_author_and_only_the_first_line() {
        assert_eq!(
            reply_preview(
                MessageId::new(),
                Some(&original("Does 5 PM work for you?")),
                80,
                ShowIds::Hide,
                UserNames::default()
            ),
            "  ┌─ mandar: Does 5 PM work for you?"
        );
        for body in [
            "First line\nSecond line",
            "First line\r\nSecond line",
            "First line\n",
        ] {
            assert_eq!(
                reply_preview(
                    MessageId::new(),
                    Some(&original(body)),
                    80,
                    ShowIds::Hide,
                    UserNames::default()
                ),
                "  ┌─ mandar: First line ..."
            );
        }
    }

    #[test]
    fn width_limit_includes_indent_author_and_multiline_marker() {
        assert_eq!(
            reply_preview(
                MessageId::new(),
                Some(&original("abcdefghijklmnop")),
                22,
                ShowIds::Hide,
                UserNames::default()
            ),
            "  ┌─ mandar: abcdef..."
        );
        assert_eq!(
            reply_preview(
                MessageId::new(),
                Some(&original("First line\nSecond")),
                26,
                ShowIds::Hide,
                UserNames::default()
            ),
            "  ┌─ mandar: First line..."
        );
    }

    #[test]
    fn full_ids_are_shared_by_message_labels_and_preview_widths() {
        let preview = original("abcdefghijklmnop");
        let id = "7f3b0d26-0000-4000-8000-000000000001";
        let message_id: MessageId = id.parse().unwrap();
        assert_eq!(
            author_label(
                preview.author.as_ref(),
                None,
                message_id,
                ShowIds::Ids,
                UserNames::default()
            ),
            format!("mandar [{id}]")
        );
        assert_eq!(
            reply_preview(
                message_id,
                Some(&preview),
                80,
                ShowIds::Ids,
                UserNames::default()
            ),
            format!("  ┌─ mandar [{id}]: abcdefghijklmnop")
        );
        assert_eq!(
            reply_preview(
                message_id,
                Some(&preview),
                61,
                ShowIds::Ids,
                UserNames::default()
            ),
            format!("  ┌─ mandar [{id}]: abcdef...")
        );
        for columns in [0, 1, 2, 8, 16] {
            assert_eq!(
                reply_preview(
                    message_id,
                    Some(&preview),
                    columns,
                    ShowIds::Ids,
                    UserNames::default()
                ),
                format!("  ┌─ mandar [{id}]: ...")
            );
            assert_eq!(
                reply_preview(
                    message_id,
                    Some(&preview),
                    columns,
                    ShowIds::Hide,
                    UserNames::default()
                ),
                "  ┌─ mandar: ..."
            );
        }
    }

    #[test]
    fn unicode_previews_preserve_graphemes_and_fit_unjoined_emoji() {
        // Keep graphemes intact and allow eight columns for four unjoined emoji.
        // Even the fast path must allow for terminals that do not join them.
        for (input, columns, expected) in [
            ("a界e\u{301}👨‍👩‍👧‍👦bcdef", 8, "a界e\u{301}..."),
            ("👨‍👩‍👧‍👦123456789", 12, "👨‍👩‍👧‍👦1..."),
            ("👨‍👩‍👧‍👦abcd", 8, "..."),
        ] {
            assert_eq!(truncate_preview(input, columns), expected);
        }
        for columns in 0..3 {
            assert_eq!(truncate_preview("hello", columns), ".".repeat(columns));
        }
        let preview = reply_preview(
            MessageId::new(),
            Some(&original(
                "5. Unicode width: 界界界 cafe\u{301} 👨‍👩‍👧‍👦. Wide characters and combined emoji should stay intact when truncated.",
            )),
            80,
            ShowIds::Hide,
            UserNames::default(),
        );
        let separate_columns: usize =
            preview.chars().map(|c| c.width().unwrap_or(0)).sum();
        assert!(separate_columns <= 80);
        assert!(preview.ends_with("..."));
    }

    #[test]
    fn deleted_or_missing_targets_do_not_expose_text() {
        let mut preview = original("erased text");
        preview.content = MessageContent::Deleted {
            body: (),
            deleted_at: OffsetDateTime::UNIX_EPOCH,
        };
        assert_eq!(
            reply_preview(
                MessageId::new(),
                Some(&preview),
                80,
                ShowIds::Hide,
                UserNames::default()
            ),
            "  ┌─ Original message was deleted"
        );
        assert_eq!(
            reply_preview(
                MessageId::new(),
                None,
                80,
                ShowIds::Hide,
                UserNames::default()
            ),
            "  ┌─ Original message unavailable"
        );
    }
}
