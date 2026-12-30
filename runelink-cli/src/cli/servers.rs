use runelink_client::requests;
use runelink_types::server::{
    NewServer, NewServerMembership, ServerId, ServerMove, ServerRef,
    ServerRole, ServerUpdate, ServerVisibility,
};

use crate::error::CliError;
use crate::util::{
    format_timestamp, parse_optional_host_input, preview_label, server_label,
};

use super::{
    bans::{BanArgs, handle_ban_commands},
    channels::parse_index,
    context::CliContext,
    input::{read_input, unwrap_or_prompt},
    invites::{InviteArgs, handle_invite_commands},
    members::{MemberArgs, handle_member_commands},
    select::{ServerSelectionType, get_server_selection, select_inline},
};

#[derive(clap::Args, Debug)]
pub struct ServerArgs {
    #[clap(subcommand)]
    pub command: ServerCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum ServerCommands {
    /// Edit an existing server
    Edit(ServerEditArgs),
    /// List all servers
    List(ServerListArgs),
    /// Get a server
    Get(ServerGetArg),
    /// Create a new server
    Create(ServerCreateArgs),
    /// Join a server
    Join(ServerJoinArgs),
    /// Leave a server
    Leave(ServerLeaveArgs),
    /// Move a server in your list, which only changes the order you see
    Move(ServerMoveArgs),
    /// Delete a server
    Delete(ServerDeleteArgs),
    /// Manage a server's members
    Member(MemberArgs),
    /// Manage invites to a private server (server admins only)
    Invite(InviteArgs),
    /// Manage who is kept out of a server (server admins only)
    Ban(BanArgs),
}

#[derive(clap::Args, Debug)]
pub struct ServerListArgs {
    /// The host to list servers from (if not provided, lists servers the user is a member of)
    #[clap(long)]
    pub host: Option<String>,
    /// Mark the private servers you're invited to, which tells the host who you are
    #[clap(long, requires = "host")]
    pub show_invited: bool,
}

#[derive(clap::Args, Debug)]
pub struct ServerGetArg {
    /// The ID of the server (prompts for one of yours when omitted)
    #[clap(long)]
    pub server_id: Option<ServerId>,
    /// The host of the server
    #[clap(long, requires = "server_id")]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct ServerCreateArgs {
    /// The title of the server
    #[clap(long)]
    pub title: Option<String>,
    /// The description of the server
    #[clap(long)]
    pub description: Option<String>,
    /// Skip description cli prompt
    #[clap(long)]
    pub no_description: bool,
    /// Who can join: anyone, or only people with an invite
    #[clap(long, value_enum)]
    pub visibility: Option<VisibilityArg>,
    /// Whether to show the server's title and description to people who
    /// aren't in it (default: only if it's public)
    #[clap(long, value_name = "BOOL")]
    pub discoverable: Option<bool>,
    /// Don't create the default "general" text channel
    #[clap(long)]
    pub no_default_channels: bool,
    /// The host of the server
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct ServerJoinArgs {
    /// The ID of the server
    #[clap(long)]
    pub server_id: Option<ServerId>,
    /// The code of an invite to it, if it's private and you weren't invited by
    /// name
    #[clap(long, requires = "server_id")]
    pub invite_code: Option<String>,
    /// The host of the server
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct ServerLeaveArgs {
    /// The ID of the server to leave
    #[clap(long)]
    pub server_id: Option<ServerId>,
    /// The host of the server
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct ServerMoveArgs {
    /// The ID of the server to move
    #[clap(long)]
    pub server_id: Option<ServerId>,
    /// The new index among your servers, starting from 0, or -1 for last
    #[clap(long, allow_negative_numbers = true, value_parser = parse_index)]
    pub index: Option<u32>,
    /// The host of the server
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct ServerDeleteArgs {
    /// The ID of the server to delete
    #[clap(long)]
    pub server_id: Option<ServerId>,
    /// The host of the server
    #[clap(long)]
    pub host: Option<String>,
}

pub async fn handle_server_commands(
    ctx: &mut CliContext<'_>,
    server_args: &ServerArgs,
) -> Result<(), CliError> {
    match &server_args.command {
        ServerCommands::Edit(edit_args) => {
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let server_ref = ServerRef::new(
                ctx.resource_host(edit_args.host.as_deref())?,
                edit_args.server_id,
            );
            let original = requests::servers::fetch_by_id(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
            )
            .await?;
            let update = ServerUpdate {
                title: edit_args.title.clone(),
                description: if edit_args.clear_description {
                    Some(None)
                } else {
                    edit_args.description.clone().map(Some)
                },
                visibility: edit_args.visibility.map(Into::into),
                discoverable: edit_args.discoverable,
                expected_updated_at: original.updated_at,
            };
            let resource = requests::servers::update(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                &update,
            )
            .await?;
            ctx.output(&resource, || {
                println!(
                    "Updated server: {}",
                    server_label(&resource, ctx.show_ids, ctx.show_hosts)
                )
            })?;
        }

        ServerCommands::List(list_args) => {
            let api_url = ctx.home_api_url().await?;
            let target_host = parse_optional_host_input(
                list_args.host.as_deref(),
                ctx.strict_input,
            )?;

            if let Some(host) = &target_host {
                // List all servers in the specified host
                let access_token = if list_args.show_invited {
                    Some(ctx.get_access_token().await?)
                } else {
                    None
                };
                let servers = requests::servers::fetch_discoverable(
                    ctx.client,
                    &api_url,
                    access_token.as_deref(),
                    Some(host),
                )
                .await?;
                ctx.output(&servers, || {
                    if servers.is_empty() {
                        println!("No servers found in host: {host}");
                    }
                    for server in &servers {
                        let label =
                            preview_label(server, ctx.show_ids, ctx.show_hosts);
                        if server.invited {
                            println!("{label} - invited");
                        } else {
                            println!("{label}");
                        }
                    }
                })?;
            } else {
                // List the servers the user is in, in the order they keep them
                let access_token = ctx.get_access_token().await?;
                let account = ctx.account.ok_or(CliError::MissingAccount)?;
                let memberships = requests::memberships::fetch_by_user(
                    ctx.client,
                    &api_url,
                    &access_token,
                    account.user_ref.clone(),
                )
                .await?;
                ctx.output(&memberships, || {
                    if memberships.is_empty() {
                        println!(
                            "No servers joined.\n\
                            For more information, try `rune server --help`."
                        )
                    }
                    for membership in &memberships {
                        let label = server_label(
                            &membership.server,
                            ctx.show_ids,
                            ctx.show_hosts,
                        );
                        if membership.role == ServerRole::Admin {
                            println!("{label} - admin");
                        } else {
                            println!("{label}");
                        }
                    }
                })?;
            }
        }

        ServerCommands::Get(get_args) => {
            let server_ref = if let Some(server_id) = get_args.server_id {
                let host = ctx.resource_host(get_args.host.as_deref())?;
                ServerRef::new(host, server_id)
            } else {
                // The picker's servers may be cached copies, so the server is
                // fetched from its host either way
                get_server_selection(
                    ctx,
                    ServerSelectionType::MemberOnly,
                    "--server-id",
                )
                .await?
                .to_ref()
            };
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let server = requests::servers::fetch_by_id(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
            )
            .await?;
            ctx.output(&server, || {
                println!("Title: {}", server.title);
                if let Some(description) = &server.description {
                    println!("Description: {description}");
                }
                let visibility = match server.visibility {
                    ServerVisibility::Public => "public",
                    ServerVisibility::Private => "private",
                };
                println!("Visibility: {visibility}");
                println!("Discoverable: {}", server.discoverable);
                println!("Host: {}", server.host);
                println!("ID: {}", server.id);
                println!("Created: {}", format_timestamp(server.created_at));
                println!("Updated: {}", format_timestamp(server.updated_at));
            })?;
        }

        ServerCommands::Create(create_args) => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let target_host = parse_optional_host_input(
                create_args.host.as_deref(),
                ctx.strict_input,
            )?;
            let title = unwrap_or_prompt(
                create_args.title.clone(),
                "Server Title",
                "--title",
            )?;
            let description = if create_args.description.is_some() {
                create_args.description.clone()
            } else if create_args.no_description {
                None
            } else {
                read_input("Server Description (leave blank for none):\n> ")?
            };
            let visibility = match create_args.visibility {
                Some(visibility) => visibility,
                None => {
                    let visibility = *select_inline(
                        &[VisibilityArg::Public, VisibilityArg::Private],
                        "Who can join",
                        "--visibility",
                        |visibility| match visibility {
                            VisibilityArg::Public => "anyone".into(),
                            VisibilityArg::Private => {
                                "only people with an invite".into()
                            }
                        },
                    )?
                    .ok_or(CliError::Cancellation)?;
                    eprintln!();
                    visibility
                }
            };
            let new_server = NewServer {
                title,
                description,
                visibility: visibility.into(),
                discoverable: create_args.discoverable,
                default_channels: !create_args.no_default_channels,
            };
            let server = requests::servers::create(
                ctx.client,
                &api_url,
                &access_token,
                &new_server,
                target_host.as_ref(),
            )
            .await?;
            ctx.output(&server, || {
                println!(
                    "Created server: {}",
                    server_label(&server, ctx.show_ids, ctx.show_hosts)
                )
            })?;
        }

        ServerCommands::Join(join_args) => {
            let account = ctx.account.ok_or(CliError::MissingAccount)?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let host = ctx.resource_host(join_args.host.as_deref())?;
            let server = if let Some(server_id) = join_args.server_id {
                requests::servers::fetch_preview(
                    ctx.client,
                    &api_url,
                    &access_token,
                    &ServerRef::new(host, server_id),
                    join_args.invite_code.as_deref(),
                )
                .await?
            } else {
                get_server_selection(
                    ctx,
                    ServerSelectionType::Joinable { host: &host },
                    "--server-id",
                )
                .await?
            };
            let new_member = NewServerMembership {
                user_ref: account.user_ref.clone(),
                server_ref: server.to_ref(),
                invite_code: join_args.invite_code.clone(),
            };
            let membership = requests::memberships::create(
                ctx.client,
                &api_url,
                &access_token,
                &new_member,
            )
            .await?;
            ctx.output(&membership, || {
                println!(
                    "Joined server: {}",
                    preview_label(&server, ctx.show_ids, ctx.show_hosts)
                )
            })?;
        }

        ServerCommands::Leave(leave_args) => {
            let account = ctx.account.ok_or(CliError::MissingAccount)?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let (server_ref, label) =
                if let Some(server_id) = leave_args.server_id {
                    // Not looked up, since they may have been removed already
                    let host = ctx.resource_host(leave_args.host.as_deref())?;
                    (ServerRef::new(host, server_id), server_id.to_string())
                } else {
                    let server = get_server_selection(
                        ctx,
                        ServerSelectionType::MemberOnly,
                        "--server-id",
                    )
                    .await?;
                    let label =
                        preview_label(&server, ctx.show_ids, ctx.show_hosts);
                    (server.to_ref(), label)
                };
            requests::memberships::delete(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                account.user_ref.clone(),
            )
            .await?;
            ctx.message(format!("Left server: {label}"));
        }

        ServerCommands::Move(move_args) => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            let (server_ref, label) =
                if let Some(server_id) = move_args.server_id {
                    let host = ctx.resource_host(move_args.host.as_deref())?;
                    (ServerRef::new(host, server_id), server_id.to_string())
                } else {
                    let server = get_server_selection(
                        ctx,
                        ServerSelectionType::MemberOnly,
                        "--server-id",
                    )
                    .await?;
                    let label =
                        preview_label(&server, ctx.show_ids, ctx.show_hosts);
                    (server.to_ref(), label)
                };
            let index = match move_args.index {
                Some(index) => index,
                None => {
                    read_input("Index among your servers (defaults to last): ")?
                        .map_or(Ok(u32::MAX), |input| parse_index(&input))
                        .map_err(CliError::InvalidArgument)?
                }
            };
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let server_refs = requests::servers::move_server(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                &ServerMove { index },
            )
            .await?;
            ctx.output(&server_refs, || println!("Moved server: {label}"))?;
        }

        ServerCommands::Delete(delete_args) => {
            ctx.account.ok_or(CliError::MissingAccount)?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let server_ref = if let Some(server_id) = delete_args.server_id {
                ServerRef::new(
                    ctx.resource_host(delete_args.host.as_deref())?,
                    server_id,
                )
            } else {
                get_server_selection(
                    ctx,
                    ServerSelectionType::MemberOnly,
                    "--server-id",
                )
                .await?
                .to_ref()
            };
            // Fetched first to name it once it's gone
            let server = requests::servers::fetch_by_id(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
            )
            .await?;
            requests::servers::delete(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
            )
            .await?;
            ctx.message(format!(
                "Deleted server: {}",
                server_label(&server, ctx.show_ids, ctx.show_hosts)
            ));
        }

        ServerCommands::Member(member_args) => {
            handle_member_commands(ctx, member_args).await?;
        }

        ServerCommands::Invite(invite_args) => {
            handle_invite_commands(ctx, invite_args).await?;
        }

        ServerCommands::Ban(ban_args) => {
            handle_ban_commands(ctx, ban_args).await?;
        }
    }
    Ok(())
}

#[derive(clap::Args, Debug)]
pub struct ServerEditArgs {
    #[clap(long)]
    pub server_id: ServerId,
    #[clap(long)]
    pub host: Option<String>,
    /// New title
    #[clap(long)]
    pub title: Option<String>,
    /// New description
    #[clap(long, conflicts_with = "clear_description")]
    pub description: Option<String>,
    /// Remove the description
    #[clap(long)]
    pub clear_description: bool,
    /// Who can join: anyone, or only people with an invite
    #[clap(long, value_enum)]
    pub visibility: Option<VisibilityArg>,
    /// Whether to show the server's title and description to people who
    /// aren't in it. Changing the visibility resets this unless it's also
    /// given.
    #[clap(long, value_name = "BOOL")]
    pub discoverable: Option<bool>,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum VisibilityArg {
    Public,
    Private,
}

impl From<VisibilityArg> for ServerVisibility {
    fn from(visibility: VisibilityArg) -> Self {
        match visibility {
            VisibilityArg::Public => Self::Public,
            VisibilityArg::Private => Self::Private,
        }
    }
}
