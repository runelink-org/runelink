use std::collections::HashMap;

use runelink_client::requests;
use runelink_types::{
    channel::TextChannelRef,
    message::{MessageId, MessageRef},
    read_position::{MessagePosition, ReadPositionSummary, UNREAD_COUNT_LIMIT},
};

use crate::{
    error::CliError,
    util::{
        ShowIds, channel_label, format_timestamp, list_label, server_label,
    },
};

use super::{context::CliContext, dms, messages::TextChannelArgs};

#[derive(clap::Args, Debug)]
pub struct ReadPositionArgs {
    #[clap(subcommand)]
    pub command: ReadPositionCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum ReadPositionCommands {
    /// List your read positions in every channel and DM, with how many
    /// messages are unread
    List,
    /// Get your read position in a channel or DM
    Get(TextChannelArgs),
    /// Mark a message and everything before it read (also `message
    /// mark-read`)
    Set(MarkReadArgs),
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

pub async fn handle_read_position_commands(
    ctx: &mut CliContext<'_>,
    args: &ReadPositionArgs,
) -> Result<(), CliError> {
    match &args.command {
        ReadPositionCommands::List => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let summaries = requests::read_positions::fetch_all(
                ctx.client,
                &api_url,
                &access_token,
            )
            .await?;
            let labels = if ctx.json || summaries.is_empty() {
                HashMap::new()
            } else {
                channel_labels(ctx).await?
            };
            ctx.output(&summaries, || {
                if summaries.is_empty() {
                    println!("No channels or DMs to show.");
                }
                let mut lines: Vec<_> = summaries
                    .iter()
                    .map(|summary| {
                        let label = labels
                            .get(&summary.text_channel_ref)
                            .cloned()
                            .unwrap_or_else(|| {
                                summary.text_channel_ref.to_string()
                            });
                        (label, unread_label(summary.unread_count))
                    })
                    .collect();
                lines.sort();
                for (label, unread) in lines {
                    println!("{label}: {unread}");
                }
            })?;
        }

        ReadPositionCommands::Get(channel_args) => {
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
            .await?;
            ctx.output(&summary, || print_summary(&summary, ctx.show_ids))?;
        }

        ReadPositionCommands::Set(mark_args) => {
            mark_read(ctx, mark_args).await?;
        }
    }
    Ok(())
}

/// Mark a message and everything before it read, for `read-position set` and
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
        let status = if position.message.id == message_ref.id {
            "Marked read up to message"
        } else {
            "Already read up to a later message"
        };
        println!(
            "{}",
            list_label(status, ctx.show_ids.own(position.message.id))
        );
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

/// Labels for the text channels of the account's servers and DM channels.
/// Those that can't be fetched are left out, and their channels are shown by
/// reference instead.
async fn channel_labels(
    ctx: &mut CliContext<'_>,
) -> Result<HashMap<TextChannelRef, String>, CliError> {
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let mut labels = HashMap::new();
    let memberships = requests::memberships::fetch_by_user(
        ctx.client,
        &api_url,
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
        for channel in &server.channels {
            if let Some(text_channel_ref) = channel.text_channel_ref() {
                let label = format!(
                    "{} {}",
                    server_label(&server.server, ctx.show_ids, ctx.show_hosts),
                    channel_label(channel, ctx.show_ids)
                );
                labels.insert(text_channel_ref, label);
            }
        }
    }
    for membership in dms::fetch_memberships(ctx).await.unwrap_or_default() {
        if let Ok(label) =
            dms::dm_channel_label(ctx, &membership.dm_channel).await
        {
            labels.insert(membership.dm_channel.text_channel_ref(), label);
        }
    }
    Ok(labels)
}
