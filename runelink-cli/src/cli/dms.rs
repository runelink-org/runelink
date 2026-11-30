use runelink_client::requests;
use runelink_types::{
    dm_channel::{
        DmChannel, DmChannelContent, DmChannelId, DmChannelMember,
        DmChannelMembership, DmChannelRef, DmChannelRole, DmChannelUpdate,
        NewDmChannel, NewDmChannelMembership,
    },
    user::UserRef,
};
use serde::Serialize;

use crate::{
    error::CliError,
    util::{
        list_label, parse_optional_host_input, parse_optional_user_ref_input,
    },
};

use super::{
    context::CliContext,
    input::{is_non_interactive, missing_argument},
    members::RoleArg,
    select::select_inline,
};

#[derive(clap::Args, Debug)]
pub struct DmArgs {
    #[clap(subcommand)]
    pub command: DmCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum DmCommands {
    /// List your DM channels, most recent first
    List(DmListArgs),
    /// Start a one-to-one DM channel, or a group with --group
    Create(DmCreateArgs),
    /// Get a DM channel
    Get(DmChannelArgs),
    /// Set or clear a group DM channel's title (admins only)
    Rename(DmRenameArgs),
    /// List a DM channel's members
    Members(DmChannelArgs),
    /// Add a member to a group DM channel
    Add(DmMemberArgs),
    /// Change a group DM channel member's role (admins only)
    Role(DmRoleArgs),
    /// Remove a member from a group DM channel (admins only)
    Remove(DmMemberArgs),
    /// Leave a group DM channel
    Leave(DmChannelArgs),
}

#[derive(clap::Args, Debug)]
pub struct DmListArgs {
    /// Show the full DM channel ID
    #[clap(long)]
    pub show_ids: bool,
}

#[derive(clap::Args, Debug)]
pub struct DmCreateArgs {
    /// The other users, as NAME@HOST (repeatable)
    #[clap(long = "user", value_name = "NAME@HOST", required = true)]
    pub users: Vec<String>,
    /// Create a group DM channel, even with only one other user
    #[clap(long)]
    pub group: bool,
    /// The group's title
    #[clap(long, requires = "group")]
    pub title: Option<String>,
    /// The host to own the DM channel (default: your home host)
    #[clap(long)]
    pub target_host: Option<String>,
}

/// The DM channel to act on. Prompts for one of yours when no ID is given.
#[derive(clap::Args, Debug)]
pub struct DmChannelArgs {
    /// The ID of the DM channel
    #[clap(long)]
    pub dm_channel_id: Option<DmChannelId>,
    /// The host of the DM channel
    #[clap(long, requires = "dm_channel_id")]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct DmRenameArgs {
    #[clap(flatten)]
    pub dm_channel: DmChannelArgs,
    /// The new title
    #[clap(long, conflicts_with = "clear", required_unless_present = "clear")]
    pub title: Option<String>,
    /// Remove the title
    #[clap(long)]
    pub clear: bool,
}

#[derive(clap::Args, Debug)]
pub struct DmMemberArgs {
    #[clap(flatten)]
    pub dm_channel: DmChannelArgs,
    /// The member's user reference
    #[clap(long, value_name = "NAME@HOST")]
    pub user: String,
}

#[derive(clap::Args, Debug)]
pub struct DmRoleArgs {
    #[clap(flatten)]
    pub member: DmMemberArgs,
    /// The member's new role
    #[clap(long, value_enum)]
    pub role: RoleArg,
}

fn parse_user(input: &str, strict: bool) -> Result<UserRef, CliError> {
    parse_optional_user_ref_input(Some(input), strict)?.ok_or_else(|| {
        CliError::InvalidArgument("Expected a user as NAME@HOST".into())
    })
}

/// A DM channel member in `dm members` output.
#[derive(Serialize)]
struct MemberOutput<'a> {
    dm_channel_ref: &'a DmChannelRef,
    #[serde(flatten)]
    member: &'a DmChannelMember,
}

/// What a DM channel is called for `me`: the other user of a one-to-one DM
/// channel, or a group's title.
fn dm_channel_label(dm_channel: &DmChannel, me: &UserRef) -> String {
    match &dm_channel.content {
        DmChannelContent::OneToOne { user_refs } => user_refs
            .iter()
            .find(|user_ref| *user_ref != me)
            .unwrap_or(&user_refs[0])
            .to_string(),
        DmChannelContent::Group { title: Some(title) } => title.clone(),
        DmChannelContent::Group { title: None } => "Untitled group".into(),
    }
}

fn member_label(member: &DmChannelMember) -> String {
    match member.role {
        DmChannelRole::Admin => format!("{} - admin", member.user),
        DmChannelRole::Member => member.user.to_string(),
    }
}

/// The DM channel that `args` name, or one the user selects from theirs.
async fn resolve_dm_channel_ref(
    ctx: &mut CliContext<'_>,
    args: &DmChannelArgs,
) -> Result<DmChannelRef, CliError> {
    if let Some(dm_channel_id) = args.dm_channel_id {
        let host = ctx.resource_host(args.host.as_deref())?;
        return Ok(DmChannelRef::new(host, dm_channel_id));
    }
    if is_non_interactive() {
        return Err(missing_argument("--dm-channel-id"));
    }
    let memberships = fetch_memberships(ctx).await?;
    if memberships.is_empty() {
        return Err(CliError::NoActionPossible(
            "You have no DM channels.".into(),
        ));
    }
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    let membership = select_inline(
        &memberships,
        "Select DM channel",
        "--dm-channel-id",
        |membership| {
            dm_channel_label(&membership.dm_channel, &account.user_ref)
        },
    )?
    .ok_or(CliError::Cancellation)?;
    eprintln!();
    Ok(membership.dm_channel.to_ref())
}

async fn fetch_memberships(
    ctx: &mut CliContext<'_>,
) -> Result<Vec<DmChannelMembership>, CliError> {
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    Ok(requests::dm_channels::fetch_by_user(
        ctx.client,
        &api_url,
        &access_token,
        &account.user_ref,
    )
    .await?)
}

/// Resolve a DM channel's text channel, for `message` commands.
pub async fn resolve_text_channel(
    ctx: &mut CliContext<'_>,
    dm_channel_id: DmChannelId,
    host: Option<&str>,
) -> Result<runelink_types::channel::TextChannelRef, CliError> {
    let dm_channel_ref =
        DmChannelRef::new(ctx.resource_host(host)?, dm_channel_id);
    Ok(fetch_dm_channel(ctx, &dm_channel_ref)
        .await?
        .text_channel_ref())
}

async fn fetch_dm_channel(
    ctx: &mut CliContext<'_>,
    dm_channel_ref: &DmChannelRef,
) -> Result<DmChannel, CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    Ok(requests::dm_channels::fetch_by_id(
        ctx.client,
        &api_url,
        &access_token,
        dm_channel_ref,
    )
    .await?)
}

pub async fn handle_dm_commands(
    ctx: &mut CliContext<'_>,
    dm_args: &DmArgs,
) -> Result<(), CliError> {
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    match &dm_args.command {
        DmCommands::List(list_args) => {
            let memberships = fetch_memberships(ctx).await?;
            ctx.output(&memberships, || {
                for membership in &memberships {
                    let dm_channel = &membership.dm_channel;
                    println!(
                        "{}",
                        list_label(
                            dm_channel_label(dm_channel, &account.user_ref),
                            dm_channel.id,
                            list_args.show_ids,
                        )
                    );
                }
            })?;
        }

        DmCommands::Create(create_args) => {
            let user_refs = create_args
                .users
                .iter()
                .map(|user| parse_user(user, ctx.strict_input))
                .collect::<Result<Vec<_>, _>>()?;
            let new_dm_channel = match (create_args.group, user_refs.as_slice())
            {
                (false, [user_ref]) => NewDmChannel::OneToOne {
                    user_ref: user_ref.clone(),
                },
                (false, _) => {
                    return Err(CliError::InvalidArgument(
                        "Use --group for a DM channel with more than one \
                         other user."
                            .into(),
                    ));
                }
                (true, _) => NewDmChannel::Group {
                    title: create_args.title.clone(),
                    user_refs,
                },
            };
            let target_host = parse_optional_host_input(
                create_args.target_host.as_deref(),
                ctx.strict_input,
            )?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let dm_channel = requests::dm_channels::create(
                ctx.client,
                &api_url,
                &access_token,
                &new_dm_channel,
                target_host.as_ref(),
            )
            .await?;
            ctx.output(&dm_channel, || {
                println!(
                    "Created DM channel: {} [{}]",
                    dm_channel_label(&dm_channel, &account.user_ref),
                    dm_channel.id
                )
            })?;
        }

        DmCommands::Get(get_args) => {
            let dm_channel_ref = resolve_dm_channel_ref(ctx, get_args).await?;
            let dm_channel = fetch_dm_channel(ctx, &dm_channel_ref).await?;
            ctx.output(&dm_channel, || {
                println!(
                    "{} ({}, text channel {})",
                    dm_channel_label(&dm_channel, &account.user_ref),
                    dm_channel.kind(),
                    dm_channel.text_channel_id
                )
            })?;
        }

        DmCommands::Rename(rename_args) => {
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, &rename_args.dm_channel).await?;
            let original = fetch_dm_channel(ctx, &dm_channel_ref).await?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let update = DmChannelUpdate {
                expected_updated_at: original.updated_at,
                title: Some(rename_args.title.clone()),
            };
            let dm_channel = requests::dm_channels::update(
                ctx.client,
                &api_url,
                &access_token,
                &dm_channel_ref,
                &update,
            )
            .await?;
            ctx.output(&dm_channel, || {
                println!(
                    "Updated DM channel: {}",
                    dm_channel_label(&dm_channel, &account.user_ref)
                )
            })?;
        }

        DmCommands::Members(members_args) => {
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, members_args).await?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let members = requests::dm_channels::fetch_members(
                ctx.client,
                &api_url,
                &access_token,
                &dm_channel_ref,
            )
            .await?;
            let output: Vec<_> = members
                .iter()
                .map(|member| MemberOutput {
                    dm_channel_ref: &dm_channel_ref,
                    member,
                })
                .collect();
            ctx.output(&output, || {
                for member in &members {
                    println!("{}", member_label(member));
                }
            })?;
        }

        DmCommands::Add(member_args) => {
            upsert_member(ctx, member_args, DmChannelRole::Member, false)
                .await?;
        }

        DmCommands::Role(role_args) => {
            upsert_member(ctx, &role_args.member, role_args.role.into(), true)
                .await?;
        }

        DmCommands::Remove(member_args) => {
            let user_ref = parse_user(&member_args.user, ctx.strict_input)?;
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, &member_args.dm_channel).await?;
            delete_member(ctx, &dm_channel_ref, &user_ref).await?;
            ctx.message(format!("Removed member: {user_ref}"));
        }

        DmCommands::Leave(leave_args) => {
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, leave_args).await?;
            delete_member(ctx, &dm_channel_ref, &account.user_ref).await?;
            ctx.message(format!("Left DM channel: {}", dm_channel_ref.id));
        }
    }
    Ok(())
}

async fn upsert_member(
    ctx: &mut CliContext<'_>,
    args: &DmMemberArgs,
    role: DmChannelRole,
    existing: bool,
) -> Result<(), CliError> {
    let user_ref = parse_user(&args.user, ctx.strict_input)?;
    let dm_channel_ref = resolve_dm_channel_ref(ctx, &args.dm_channel).await?;
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    // The same request adds members and changes roles, so a typo must not
    // add someone, and an add must not change a member's role.
    let members = requests::dm_channels::fetch_members(
        ctx.client,
        &api_url,
        &access_token,
        &dm_channel_ref,
    )
    .await?;
    let member = members
        .iter()
        .any(|member| member.user.as_ref() == user_ref);
    if member != existing {
        let state = if existing { "not" } else { "already" };
        return Err(CliError::InvalidArgument(format!(
            "{user_ref} is {state} a member of the DM channel"
        )));
    }
    let membership = requests::dm_channels::upsert_membership(
        ctx.client,
        &api_url,
        &access_token,
        &NewDmChannelMembership {
            dm_channel_ref: dm_channel_ref.clone(),
            user_ref,
            role,
        },
    )
    .await?;
    let member = DmChannelMember::from(membership);
    let output = MemberOutput {
        dm_channel_ref: &dm_channel_ref,
        member: &member,
    };
    ctx.output(&output, || {
        let verb = if existing { "Updated" } else { "Added" };
        println!("{verb} member: {}", member_label(&member))
    })
}

async fn delete_member(
    ctx: &mut CliContext<'_>,
    dm_channel_ref: &DmChannelRef,
    user_ref: &UserRef,
) -> Result<(), CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    requests::dm_channels::delete_membership(
        ctx.client,
        &api_url,
        &access_token,
        dm_channel_ref,
        user_ref,
    )
    .await?;
    Ok(())
}
