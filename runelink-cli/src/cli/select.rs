use crossterm::{
    cursor::{Hide, MoveToColumn, MoveUp, Show},
    event::{Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers},
    execute,
    style::{Print, Stylize},
    terminal::{Clear, ClearType, disable_raw_mode, enable_raw_mode},
};
use runelink_client::requests;
use runelink_types::{
    channel::{ServerChannel, ServerChannelId, ServerChannelRef},
    host::Host,
    server::{Server, ServerId, ServerPreview, ServerRef, ServerVisibility},
    thread::{ServerThread, ServerThreadId, ServerThreadRef},
};
use std::collections::HashSet;
use std::fmt;
use std::io::Write;

use crate::{
    error::CliError,
    util::{ShowIds, channel_label, preview_label, server_label},
};

use super::{
    context::CliContext,
    input::{is_non_interactive, missing_argument},
    threads::{self, thread_label},
};

/// Interactively select an item. With `--non-interactive`, fails naming the
/// `flags` that would provide the choice instead.
pub fn select_inline<'a, T, F>(
    items: &'a [T],
    prompt: &str,
    flags: &str,
    display: F,
) -> Result<Option<&'a T>, CliError>
where
    F: Fn(&T) -> String,
{
    select_tree_inline(items, prompt, flags, |_| 0, |_| true, display)
}

/// Like `select_inline`, indenting items by their tree depth while choosing.
/// Unselectable items are shown dimmed and skipped by the cursor. The
/// confirmed item is shown without its indentation.
pub fn select_tree_inline<'a, T, D, S, F>(
    items: &'a [T],
    prompt: &str,
    flags: &str,
    depth: D,
    selectable: S,
    display: F,
) -> Result<Option<&'a T>, CliError>
where
    D: Fn(&T) -> usize,
    S: Fn(&T) -> bool,
    F: Fn(&T) -> String,
{
    if is_non_interactive() {
        return Err(missing_argument(flags));
    }
    let (Some(first), Some(last)) = (
        items.iter().position(&selectable),
        items.iter().rposition(&selectable),
    ) else {
        eprintln!("(no items to select)");
        return Ok(None);
    };
    let mut stderr = std::io::stderr();
    let draw = |stderr: &mut std::io::Stderr, selected: usize| {
        for (i, item) in items.iter().enumerate() {
            let prefix = if i == selected { "> " } else { "  " };
            let row = indented(depth(item), display(item));
            let row = if selectable(item) {
                row.stylize()
            } else {
                row.dim()
            };
            execute!(
                stderr,
                Clear(ClearType::CurrentLine),
                MoveToColumn(0),
                Print(format!("{prefix}{row}\n"))
            )?;
        }
        stderr.flush()
    };

    enable_raw_mode()?;
    execute!(
        stderr,
        Hide,
        MoveToColumn(0),
        Print(format!("{}\n", prompt))
    )?;
    let mut selected = first;
    draw(&mut stderr, selected)?;
    loop {
        if let Event::Key(KeyEvent {
            kind: KeyEventKind::Press,
            code,
            modifiers,
            ..
        }) = crossterm::event::read()?
        {
            match (code, modifiers) {
                // Ctrl-C - propagate as Interrupted
                (KeyCode::Char('c'), KeyModifiers::CONTROL) => {
                    execute!(stderr, MoveToColumn(0))?;
                    disable_raw_mode()?;
                    execute!(stderr, Show)?;
                    panic!("Interrupted by Ctrl-C");
                }
                // Esc or 'q' - cancel
                (KeyCode::Esc, _) | (KeyCode::Char('q'), _) => {
                    execute!(stderr, MoveToColumn(0))?;
                    disable_raw_mode()?;
                    execute!(stderr, Show)?;
                    return Ok(None);
                }
                // Enter - confirm
                (KeyCode::Enter, _) => {
                    execute!(
                        stderr,
                        MoveUp(items.len() as u16),
                        MoveToColumn(0),
                        Clear(ClearType::FromCursorDown),
                        Print(format!("> {}\n", display(&items[selected]))),
                        MoveToColumn(0),
                    )?;
                    stderr.flush()?;
                    disable_raw_mode()?;
                    execute!(stderr, Show)?;
                    return Ok(Some(&items[selected]));
                }
                // Up or 'k'
                (KeyCode::Up, _) | (KeyCode::Char('k'), _) => {
                    if let Some(i) =
                        items[..selected].iter().rposition(&selectable)
                    {
                        selected = i;
                    }
                }
                // Down or 'j'
                (KeyCode::Down, _) | (KeyCode::Char('j'), _) => {
                    if let Some(i) =
                        items[selected + 1..].iter().position(&selectable)
                    {
                        selected += 1 + i;
                    }
                }
                (KeyCode::Char('g'), KeyModifiers::NONE)
                | (KeyCode::Home, _) => {
                    selected = first;
                }
                (KeyCode::Char('g'), KeyModifiers::SHIFT)
                | (KeyCode::Char('G'), _)
                | (KeyCode::End, _) => {
                    selected = last;
                }
                _ => {}
            }

            // Redraw the list in place
            execute!(stderr, MoveUp(items.len() as u16))?;
            draw(&mut stderr, selected)?;
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub enum ServerSelectionType<'a> {
    MemberOnly,
    All {
        host: &'a Host,
    },
    /// Servers that the user is not in and can join: public ones and those
    /// they are invited to.
    Joinable {
        host: &'a Host,
    },
}

/// Interactively select a server. `flags` name the arguments that would
/// provide the choice instead.
pub async fn get_server_selection(
    ctx: &mut CliContext<'_>,
    selection_type: ServerSelectionType<'_>,
    flags: &str,
) -> Result<ServerPreview, CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    let servers = match selection_type {
        ServerSelectionType::All { host } => {
            requests::servers::fetch_discoverable(
                ctx.client,
                &api_url,
                Some(&access_token),
                Some(host),
            )
            .await?
        }

        ServerSelectionType::MemberOnly => requests::servers::fetch_by_user(
            ctx.client,
            &api_url,
            &access_token,
            account.user_ref.clone(),
        )
        .await?
        .into_iter()
        .map(Into::into)
        .collect(),

        ServerSelectionType::Joinable { host } => {
            // Fetch all servers from the specified host
            let (all_servers_result, member_servers_result) = tokio::join!(
                requests::servers::fetch_discoverable(
                    ctx.client,
                    &api_url,
                    Some(&access_token),
                    Some(host)
                ),
                requests::servers::fetch_by_user(
                    ctx.client,
                    &api_url,
                    &access_token,
                    account.user_ref.clone(),
                )
            );
            let all_servers = all_servers_result?;
            let member_servers = member_servers_result?;
            let member_servers = member_servers
                .iter()
                .map(Server::to_ref)
                .collect::<HashSet<_>>();
            all_servers
                .into_iter()
                .filter(|s| {
                    (s.visibility == ServerVisibility::Public || s.invited)
                        && !member_servers.contains(&s.to_ref())
                })
                .collect()
        }
    };

    if servers.is_empty() {
        return Err(CliError::NoActionPossible(format!(
            "No applicable servers (viewing {:?}).\n\
                    For more information, try `rune server --help`.",
            selection_type,
        )));
    }
    let server = select_inline(&servers, "Select server", flags, |server| {
        preview_label(server, ctx.show_ids, ctx.show_hosts)
    })?
    .ok_or(CliError::Cancellation)?;
    eprintln!();
    Ok(server.clone())
}

/// A choice in `get_server_or_dms_selection`.
pub enum ServerOrDms {
    Dms,
    Server(Server),
}

/// Interactively select one of the user's servers, or their direct messages,
/// which come first like in the web client's server rail.
pub async fn get_server_or_dms_selection(
    ctx: &mut CliContext<'_>,
    flags: &str,
) -> Result<ServerOrDms, CliError> {
    if is_non_interactive() {
        return Err(missing_argument(flags));
    }
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    let servers = requests::servers::fetch_by_user(
        ctx.client,
        &api_url,
        &access_token,
        account.user_ref.clone(),
    )
    .await?;
    let choices: Vec<_> = std::iter::once(None)
        .chain(servers.iter().map(Some))
        .collect();
    let choice =
        select_inline(
            &choices,
            "Select server",
            flags,
            |choice| match choice {
                None => "[Direct messages]".into(),
                Some(server) => {
                    server_label(server, ctx.show_ids, ctx.show_hosts)
                }
            },
        )?
        .ok_or(CliError::Cancellation)?;
    eprintln!();
    Ok(match choice {
        None => ServerOrDms::Dms,
        Some(server) => ServerOrDms::Server((*server).clone()),
    })
}

/// Order channels depth-first through the category tree, with each
/// channel's depth.
pub fn tree_order(channels: &[ServerChannel]) -> Vec<(usize, &ServerChannel)> {
    let mut sorted: Vec<_> = channels.iter().collect();
    sorted.sort_by_key(|c| (c.position, c.id.as_uuid()));
    let mut ordered = Vec::with_capacity(channels.len());
    let mut stack: Vec<_> = sorted
        .iter()
        .rev()
        .filter(|c| c.parent_channel_id.is_none())
        .map(|c| (0, *c))
        .collect();
    while let Some((depth, channel)) = stack.pop() {
        ordered.push((depth, channel));
        stack.extend(
            sorted
                .iter()
                .rev()
                .filter(|c| c.parent_channel_id == Some(channel.id))
                .map(|c| (depth + 1, *c)),
        );
    }
    ordered
}

/// Display an item indented by its tree depth.
pub fn indented(depth: usize, item: impl fmt::Display) -> String {
    format!("{}{item}", "  ".repeat(depth))
}

/// A row of a server's channel tree: a channel or category, or a thread
/// beneath its parent channel.
#[derive(Clone, Copy)]
pub enum TreeItem<'a> {
    Channel(&'a ServerChannel),
    Thread(&'a ServerThread),
}

impl TreeItem<'_> {
    pub fn label(self, show_ids: ShowIds) -> String {
        match self {
            Self::Channel(channel) => channel_label(channel, show_ids),
            Self::Thread(thread) => thread_label(thread, show_ids),
        }
    }
}

/// Channels in tree order, each followed by its threads one level deeper.
pub fn channel_tree<'a>(
    channels: &'a [ServerChannel],
    threads: &'a [ServerThread],
) -> Vec<(usize, TreeItem<'a>)> {
    tree_order(channels)
        .into_iter()
        .flat_map(|(depth, channel)| {
            let threads = threads.iter().filter(move |thread| {
                thread.host == channel.host
                    && thread.parent_channel_id == channel.id
            });
            std::iter::once((depth, TreeItem::Channel(channel)))
                .chain(threads.map(move |t| (depth + 1, TreeItem::Thread(t))))
        })
        .collect()
}

/// A channel, category, or thread chosen from a server's channel tree.
pub enum Selection {
    Channel(ServerChannel),
    Thread(Box<ServerThread>),
}

/// Which rows of a server's channel tree a prompt lets you choose.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Choices {
    /// Channels, categories, and threads
    Any,
    /// Channels and categories, without threads
    Channels,
    /// Text channels and threads, which hold messages
    Text,
    /// Text channels and forums, which threads start in
    Parents,
    Forums,
    Documents,
    Threads,
}

impl Choices {
    fn shows_threads(self) -> bool {
        !matches!(
            self,
            Self::Channels | Self::Parents | Self::Forums | Self::Documents
        )
    }

    fn selectable(self, item: TreeItem<'_>) -> bool {
        match (self, item) {
            (Self::Any, _)
            | (Self::Text | Self::Threads, TreeItem::Thread(_)) => true,
            (Self::Channels, TreeItem::Channel(_)) => true,
            (Self::Text, TreeItem::Channel(channel)) => channel.is_text(),
            (Self::Parents, TreeItem::Channel(channel)) => {
                channel.is_text() || channel.is_forum()
            }
            (Self::Forums, TreeItem::Channel(channel)) => channel.is_forum(),
            (Self::Documents, TreeItem::Channel(channel)) => {
                channel.is_document()
            }
            _ => false,
        }
    }

    fn prompt(self) -> &'static str {
        match self {
            Self::Any => "Select channel, category, or thread",
            Self::Channels => "Select channel or category",
            Self::Text => "Select channel or thread",
            Self::Parents => "Select channel",
            Self::Forums => "Select forum",
            Self::Documents => "Select document",
            Self::Threads => "Select thread",
        }
    }
}

/// Interactively select from a server's channel tree, which shows threads
/// as `--all-threads` says unless `choices` leaves them out. `flags` name
/// the arguments that would provide the choice instead.
pub async fn get_channel_selection(
    ctx: &mut CliContext<'_>,
    server_ref: &ServerRef,
    choices: Choices,
    flags: &str,
) -> Result<Selection, CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    let channels = requests::channels::fetch_by_server(
        ctx.client,
        &api_url,
        &access_token,
        server_ref,
    )
    .await?;
    let threads = if choices.shows_threads() {
        let joined = threads::joined_text_channels(ctx).await?;
        threads::fetch_threads(ctx, &channels, joined.as_ref()).await?
    } else {
        Vec::new()
    };
    // Rows that can't be chosen stay visible for context
    let items = channel_tree(&channels, &threads);
    if !items.iter().any(|(_, item)| choices.selectable(*item)) {
        let message = match choices {
            Choices::Threads if !ctx.all_threads => {
                "No threads available. Use --all-threads to include archived \
                 threads and those you aren't in."
            }
            Choices::Threads => "No threads available.",
            _ => {
                "No channels available.\n\
                 For more information, try `rune channel --help`."
            }
        };
        return Err(CliError::NoActionPossible(message.into()));
    }
    let (_, item) = select_tree_inline(
        &items,
        choices.prompt(),
        flags,
        |(depth, _)| *depth,
        |(_, item)| choices.selectable(*item),
        |(_, item)| item.label(ctx.show_ids),
    )?
    .ok_or(CliError::Cancellation)?;
    eprintln!();
    Ok(match item {
        TreeItem::Channel(channel) => Selection::Channel((*channel).clone()),
        TreeItem::Thread(thread) => {
            Selection::Thread(Box::new((*thread).clone()))
        }
    })
}

/// Resolve a channel or thread by ID, or prompt for one in the given server,
/// or in a server chosen at a prompt. IDs are on `host`, or the home host if
/// it is not given. `flags` name the arguments that would provide the choice
/// instead.
pub async fn get_channel_selection_with_inputs(
    ctx: &mut CliContext<'_>,
    channel_id: Option<ServerChannelId>,
    thread_id: Option<ServerThreadId>,
    server_id: Option<ServerId>,
    host: Option<&str>,
    choices: Choices,
    flags: &str,
) -> Result<Selection, CliError> {
    let host = ctx.resource_host(host)?;
    if let Some(thread_id) = thread_id {
        let thread_ref = ServerThreadRef::new(host, thread_id);
        return Ok(Selection::Thread(Box::new(
            threads::fetch_thread(ctx, &thread_ref).await?,
        )));
    }
    match (channel_id, server_id) {
        (Some(channel_id), _) => {
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let channel = requests::channels::fetch_by_id(
                ctx.client,
                &api_url,
                &access_token,
                &ServerChannelRef::new(host, channel_id),
            )
            .await?;
            Ok(Selection::Channel(channel))
        }
        (None, Some(server_id)) => {
            get_channel_selection(
                ctx,
                &ServerRef::new(host, server_id),
                choices,
                flags,
            )
            .await
        }
        (None, None) => {
            let server = get_server_selection(
                ctx,
                ServerSelectionType::MemberOnly,
                flags,
            )
            .await?;
            get_channel_selection(ctx, &server.to_ref(), choices, flags).await
        }
    }
}
