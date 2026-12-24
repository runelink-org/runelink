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
        UserNames, format_timestamp, hosted_label, parse_optional_host_input,
        parse_optional_user_ref_input, parse_user_ref_arg,
    },
};

use super::{
    context::CliContext,
    input::{is_non_interactive, missing_argument},
    members::{RoleArg, confirm_self_demotion},
    select::select_inline,
};

#[derive(clap::Args, Debug)]
pub struct DmArgs {
    #[clap(subcommand)]
    pub command: DmCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum DmCommands {
    /// List your DM channels, latest message first
    List,
    /// Start a one-to-one DM channel, or a group with --group
    Create(DmCreateArgs),
    /// Get a DM channel
    Get(DmChannelArgs),
    /// Set or clear a group DM channel's title (admins only)
    Rename(DmRenameArgs),
    /// Manage a DM channel's members
    Member(DmMemberArgs),
    /// Leave a group DM channel
    Leave(DmChannelArgs),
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
    #[clap(subcommand)]
    pub command: DmMemberCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum DmMemberCommands {
    /// List a DM channel's members
    List(DmChannelArgs),
    /// Get a DM channel member
    Get(DmMemberGetArgs),
    /// Add a user to a group DM channel (admins only to add admins)
    Add(DmMemberAddArgs),
    /// Change a group DM channel member's role (admins only)
    Edit(DmMemberEditArgs),
    /// Remove a member from a group DM channel (admins only)
    Kick(DmMemberRefArgs),
}

#[derive(clap::Args, Debug)]
pub struct DmMemberRefArgs {
    #[clap(flatten)]
    pub dm_channel: DmChannelArgs,
    /// The member's user reference
    #[clap(long, value_name = "NAME@HOST")]
    pub user: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct DmMemberGetArgs {
    #[clap(flatten)]
    pub member: DmMemberRefArgs,
    /// Show the DM channel's name, host, and ID
    #[clap(long)]
    pub show_dm: bool,
}

#[derive(clap::Args, Debug)]
pub struct DmMemberAddArgs {
    #[clap(flatten)]
    pub dm_channel: DmChannelArgs,
    /// The user to add
    #[clap(long, value_name = "NAME@HOST")]
    pub user: String,
    /// The new member's role
    #[clap(long, value_enum, default_value = "member")]
    pub role: RoleArg,
}

#[derive(clap::Args, Debug)]
pub struct DmMemberEditArgs {
    #[clap(flatten)]
    pub member: DmMemberRefArgs,
    /// The member's new role
    #[clap(long, value_enum)]
    pub role: Option<RoleArg>,
    /// Demote yourself without the confirmation prompt
    #[clap(long)]
    pub dangerously_confirm_demotion: bool,
}

/// A DM channel member in `dm member` output.
#[derive(Serialize)]
struct MemberOutput<'a> {
    dm_channel_ref: &'a DmChannelRef,
    #[serde(flatten)]
    member: &'a DmChannelMember,
}

/// A group's title, if it has one that isn't blank.
fn group_title(dm_channel: &DmChannel) -> Option<&str> {
    dm_channel
        .title()
        .map(str::trim)
        .filter(|title| !title.is_empty())
}

/// The user of a one-to-one DM channel other than `me`.
fn other_user<'a>(user_refs: &'a [UserRef; 2], me: &UserRef) -> &'a UserRef {
    if user_refs[0] == *me {
        &user_refs[1]
    } else {
        &user_refs[0]
    }
}

/// What a DM channel is called for `me`, matching the web client: a
/// one-to-one DM channel's other user, or a group's title. A group without a
/// title is named for its other members, admins first and then by name, or
/// for `me` when it has none.
fn dm_channel_name(
    dm_channel: &DmChannel,
    me: &UserRef,
    members: &[DmChannelMember],
    user_names: UserNames,
) -> String {
    // Not a member once their account is deleted
    let member_name = |user_ref: &UserRef| {
        members
            .iter()
            .find(|member| member.user.as_ref() == *user_ref)
            .map_or_else(
                || user_names.username(user_ref),
                |member| user_names.name(&member.user),
            )
    };
    if let DmChannelContent::OneToOne { user_refs } = &dm_channel.content {
        return member_name(other_user(user_refs, me));
    }
    if let Some(title) = group_title(dm_channel) {
        return title.to_string();
    }
    if let Some(names) = other_member_names(members, me, user_names) {
        return names;
    }
    // Listed members include `me`
    if members.is_empty() {
        "Group DM".into()
    } else {
        format!("{}'s Group", member_name(me))
    }
}

/// The names of a group's members other than `me`, admins first and then by
/// name, if it has any.
fn other_member_names(
    members: &[DmChannelMember],
    me: &UserRef,
    user_names: UserNames,
) -> Option<String> {
    let mut others: Vec<_> = members
        .iter()
        .filter(|member| member.user.as_ref() != *me)
        .collect();
    if others.is_empty() {
        return None;
    }
    others.sort_by_cached_key(|member| {
        (
            member.role != DmChannelRole::Admin,
            user_names.name(&member.user).to_lowercase(),
        )
    });
    Some(
        others
            .iter()
            .map(|member| user_names.name(&member.user))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

/// `dm_channel_name` for the account, fetching the members it is named for.
/// Without them, such as when the DM channel's host is unreachable, a group
/// gets the generic name, and a one-to-one DM channel the other username.
async fn fetch_dm_channel_name(
    ctx: &mut CliContext<'_>,
    dm_channel: &DmChannel,
) -> Result<String, CliError> {
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    let members = match group_title(dm_channel) {
        Some(_) => Vec::new(),
        None => fetch_members(ctx, &dm_channel.to_ref())
            .await
            .unwrap_or_default(),
    };
    Ok(dm_channel_name(
        dm_channel,
        &account.user_ref,
        &members,
        ctx.user_names(),
    ))
}

/// A DM channel's name for lists and prompts, with its optional owning host
/// and ID. Its raw ID is its text channel's.
pub(super) async fn dm_channel_label(
    ctx: &mut CliContext<'_>,
    dm_channel: &DmChannel,
) -> Result<String, CliError> {
    let name = fetch_dm_channel_name(ctx, dm_channel).await?;
    let id = ctx.show_ids.pick(
        dm_channel.id,
        Some(format!("text:{}", dm_channel.text_channel_id)),
    );
    Ok(hosted_label(name, &dm_channel.host, id, ctx.show_hosts))
}

/// `dm_channel_label`, skipped with `--json`, which doesn't print it.
async fn human_label(
    ctx: &mut CliContext<'_>,
    dm_channel: &DmChannel,
) -> Result<String, CliError> {
    if ctx.json {
        return Ok(String::new());
    }
    dm_channel_label(ctx, dm_channel).await
}

async fn fetch_members(
    ctx: &mut CliContext<'_>,
    dm_channel_ref: &DmChannelRef,
) -> Result<Vec<DmChannelMember>, CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    Ok(requests::dm_channels::fetch_members(
        ctx.client,
        &api_url,
        &access_token,
        dm_channel_ref,
    )
    .await?)
}

fn member_label(member: &DmChannelMember, user_names: UserNames) -> String {
    let user = user_names.full(&member.user);
    match member.role {
        DmChannelRole::Admin => format!("{user} - admin"),
        DmChannelRole::Member => user,
    }
}

/// The DM channel that `args` name, or one the user selects from theirs, or
/// from their groups with `groups_only`.
async fn resolve_dm_channel_ref(
    ctx: &mut CliContext<'_>,
    args: &DmChannelArgs,
    groups_only: bool,
) -> Result<DmChannelRef, CliError> {
    if let Some(dm_channel_id) = args.dm_channel_id {
        let host = ctx.resource_host(args.host.as_deref())?;
        return Ok(DmChannelRef::new(host, dm_channel_id));
    }
    if is_non_interactive() {
        return Err(missing_argument("--dm-channel-id"));
    }
    let mut memberships = fetch_memberships(ctx).await?;
    if groups_only {
        memberships.retain(|membership| {
            matches!(
                membership.dm_channel.content,
                DmChannelContent::Group { .. }
            )
        });
    }
    if memberships.is_empty() {
        let kind = if groups_only { "group " } else { "" };
        return Err(CliError::NoActionPossible(format!(
            "You have no {kind}DM channels."
        )));
    }
    let mut choices = Vec::with_capacity(memberships.len());
    for membership in &memberships {
        let label = dm_channel_label(ctx, &membership.dm_channel).await?;
        choices.push((membership, label));
    }
    let (membership, _) = select_inline(
        &choices,
        "Select DM",
        "--dm-channel-id",
        |(_, label)| label.clone(),
    )?
    .ok_or(CliError::Cancellation)?;
    eprintln!();
    Ok(membership.dm_channel.to_ref())
}

pub(super) async fn fetch_memberships(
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

/// Resolve a DM channel's text channel, or one the user selects, for
/// `message` commands.
pub async fn resolve_text_channel(
    ctx: &mut CliContext<'_>,
    dm_channel_id: Option<DmChannelId>,
    host: Option<&str>,
) -> Result<runelink_types::channel::TextChannelRef, CliError> {
    let args = DmChannelArgs {
        dm_channel_id,
        host: host.map(str::to_owned),
    };
    let dm_channel_ref = resolve_dm_channel_ref(ctx, &args, false).await?;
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
        DmCommands::List => {
            let memberships = fetch_memberships(ctx).await?;
            let mut labels = Vec::with_capacity(memberships.len());
            for membership in &memberships {
                labels.push(human_label(ctx, &membership.dm_channel).await?);
            }
            ctx.output(&memberships, || {
                for label in &labels {
                    println!("{label}");
                }
            })?;
        }

        DmCommands::Create(create_args) => {
            let user_refs = create_args
                .users
                .iter()
                .map(|user| parse_user_ref_arg(user, ctx.strict_input))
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
            let label = human_label(ctx, &dm_channel).await?;
            ctx.output(&dm_channel, || {
                println!("Created DM channel: {label}")
            })?;
        }

        DmCommands::Get(get_args) => {
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, get_args, false).await?;
            let dm_channel = fetch_dm_channel(ctx, &dm_channel_ref).await?;
            let heading = match &dm_channel.content {
                _ if ctx.json => String::new(),
                DmChannelContent::OneToOne { user_refs } => {
                    let other = other_user(user_refs, &account.user_ref);
                    let members = fetch_members(ctx, &dm_channel_ref)
                        .await
                        .unwrap_or_default();
                    let user = members
                        .iter()
                        .find(|member| member.user.as_ref() == *other)
                        .map_or_else(
                            || other.to_string(),
                            |member| ctx.user_names().full(&member.user),
                        );
                    format!("User: {user}")
                }
                DmChannelContent::Group { .. } => {
                    match group_title(&dm_channel) {
                        Some(title) => format!("Title: {title}"),
                        None => {
                            let members =
                                fetch_members(ctx, &dm_channel_ref).await?;
                            match other_member_names(
                                &members,
                                &account.user_ref,
                                ctx.user_names(),
                            ) {
                                Some(names) => format!("Title: none ({names})"),
                                None => "Title: none".into(),
                            }
                        }
                    }
                }
            };
            ctx.output(&dm_channel, || {
                println!("{heading}");
                println!("Kind: {}", dm_channel.kind());
                println!("Host: {}", dm_channel.host);
                println!("ID: {}", dm_channel.id);
                println!("Text channel ID: {}", dm_channel.text_channel_id);
                println!(
                    "Created: {}",
                    format_timestamp(dm_channel.created_at)
                );
                println!(
                    "Updated: {}",
                    format_timestamp(dm_channel.updated_at)
                );
            })?;
        }

        DmCommands::Rename(rename_args) => {
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, &rename_args.dm_channel, true)
                    .await?;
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
            let label = human_label(ctx, &dm_channel).await?;
            ctx.output(&dm_channel, || {
                println!("Updated DM channel: {label}")
            })?;
        }

        DmCommands::Member(member_args) => {
            handle_member_commands(ctx, &member_args.command).await?;
        }

        DmCommands::Leave(leave_args) => {
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, leave_args, true).await?;
            // Named first, since a former member can't fetch it
            let dm_channel = fetch_dm_channel(ctx, &dm_channel_ref).await?;
            let label = human_label(ctx, &dm_channel).await?;
            delete_member(ctx, &dm_channel_ref, &account.user_ref).await?;
            ctx.message(format!("Left DM channel: {label}"));
        }
    }
    Ok(())
}

/// Interactively select one of the members other than `excluded`.
fn select_member<'a>(
    members: &'a [DmChannelMember],
    excluded: Option<&UserRef>,
    user_names: UserNames,
) -> Result<&'a DmChannelMember, CliError> {
    if is_non_interactive() {
        return Err(missing_argument("--user"));
    }
    let members: Vec<_> = members
        .iter()
        .filter(|m| excluded.is_none_or(|e| m.user.as_ref() != *e))
        .collect();
    if members.is_empty() {
        return Err(CliError::NoActionPossible(
            "No applicable members.".into(),
        ));
    }
    let member = select_inline(&members, "Select member", "--user", |m| {
        member_label(m, user_names)
    })?
    .ok_or(CliError::Cancellation)?;
    eprintln!();
    Ok(member)
}

/// Fails early when the member would need a picker that isn't available, so
/// that a missing `--user` is reported before fetching the members.
fn check_member_input(user_ref: Option<&UserRef>) -> Result<(), CliError> {
    if user_ref.is_none() && is_non_interactive() {
        return Err(missing_argument("--user"));
    }
    Ok(())
}

/// The member that `user` names, or one the user selects.
fn resolve_member<'a>(
    members: &'a [DmChannelMember],
    user_ref: Option<&UserRef>,
    user_names: UserNames,
) -> Result<&'a DmChannelMember, CliError> {
    match user_ref {
        Some(user_ref) => members
            .iter()
            .find(|member| member.user.as_ref() == *user_ref)
            .ok_or_else(|| {
                CliError::NotFound(format!(
                    "{user_ref} is not a member of the DM channel"
                ))
            }),
        None => select_member(members, None, user_names),
    }
}

async fn upsert_member(
    ctx: &mut CliContext<'_>,
    dm_channel_ref: &DmChannelRef,
    user_ref: UserRef,
    role: DmChannelRole,
) -> Result<DmChannelMember, CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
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
    Ok(DmChannelMember::from(membership))
}

async fn handle_member_commands(
    ctx: &mut CliContext<'_>,
    command: &DmMemberCommands,
) -> Result<(), CliError> {
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    match command {
        DmMemberCommands::List(list_args) => {
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, list_args, false).await?;
            let members = fetch_members(ctx, &dm_channel_ref).await?;
            let output: Vec<_> = members
                .iter()
                .map(|member| MemberOutput {
                    dm_channel_ref: &dm_channel_ref,
                    member,
                })
                .collect();
            ctx.output(&output, || {
                for member in &members {
                    println!("{}", member_label(member, ctx.user_names()));
                }
            })?;
        }

        DmMemberCommands::Get(get_args) => {
            let user_ref = parse_optional_user_ref_input(
                get_args.member.user.as_deref(),
                ctx.strict_input,
            )?;
            check_member_input(user_ref.as_ref())?;
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, &get_args.member.dm_channel, false)
                    .await?;
            let members = fetch_members(ctx, &dm_channel_ref).await?;
            let member =
                resolve_member(&members, user_ref.as_ref(), ctx.user_names())?;
            let dm_channel_name = if get_args.show_dm && !ctx.json {
                let dm_channel = fetch_dm_channel(ctx, &dm_channel_ref).await?;
                Some(dm_channel_name(
                    &dm_channel,
                    &account.user_ref,
                    &members,
                    ctx.user_names(),
                ))
            } else {
                None
            };
            let output = MemberOutput {
                dm_channel_ref: &dm_channel_ref,
                member,
            };
            ctx.output(&output, || {
                println!("User: {}", ctx.user_names().full(&member.user));
                let role = match member.role {
                    DmChannelRole::Admin => "admin",
                    DmChannelRole::Member => "member",
                };
                println!("Role: {role}");
                println!("Joined: {}", format_timestamp(member.joined_at));
                if member.updated_at != member.joined_at {
                    println!(
                        "Updated: {}",
                        format_timestamp(member.updated_at)
                    );
                }
                if let Some(name) = &dm_channel_name {
                    println!("DM channel: {name}");
                    println!("Host: {}", dm_channel_ref.host);
                    println!("DM channel ID: {}", dm_channel_ref.id);
                }
            })?;
        }

        DmMemberCommands::Add(add_args) => {
            let user_ref =
                parse_user_ref_arg(&add_args.user, ctx.strict_input)?;
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, &add_args.dm_channel, true).await?;
            // The same request changes a member's role
            let members = fetch_members(ctx, &dm_channel_ref).await?;
            if members
                .iter()
                .any(|member| member.user.as_ref() == user_ref)
            {
                return Err(CliError::NoActionPossible(format!(
                    "{user_ref} is already a member. Use `rune dm member \
                     edit` to change their role."
                )));
            }
            let member = upsert_member(
                ctx,
                &dm_channel_ref,
                user_ref,
                add_args.role.into(),
            )
            .await?;
            let output = MemberOutput {
                dm_channel_ref: &dm_channel_ref,
                member: &member,
            };
            ctx.output(&output, || {
                println!(
                    "Added member: {}",
                    member_label(&member, ctx.user_names())
                )
            })?;
        }

        DmMemberCommands::Edit(edit_args) => {
            let user_ref = parse_optional_user_ref_input(
                edit_args.member.user.as_deref(),
                ctx.strict_input,
            )?;
            check_member_input(user_ref.as_ref())?;
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, &edit_args.member.dm_channel, true)
                    .await?;
            // Fetched first so that editing a non-member fails instead of
            // adding them, and for the current role
            let members = fetch_members(ctx, &dm_channel_ref).await?;
            let member =
                resolve_member(&members, user_ref.as_ref(), ctx.user_names())?;
            let role = match edit_args.role {
                Some(role) => role.into(),
                None => {
                    let role = *select_inline(
                        &[DmChannelRole::Member, DmChannelRole::Admin],
                        "Select role",
                        "--role",
                        |role| {
                            let name = match role {
                                DmChannelRole::Member => "member",
                                DmChannelRole::Admin => "admin",
                            };
                            if *role == member.role {
                                format!("{name} (current)")
                            } else {
                                name.into()
                            }
                        },
                    )?
                    .ok_or(CliError::Cancellation)?;
                    eprintln!();
                    role
                }
            };
            if role == member.role {
                ctx.message(format!(
                    "No change: {} is already {}",
                    member.user.as_ref(),
                    match role {
                        DmChannelRole::Member => "a member",
                        DmChannelRole::Admin => "an admin",
                    }
                ));
                return Ok(());
            }
            let user_ref = UserRef::from(member.user.clone());
            if user_ref == account.user_ref
                && member.role == DmChannelRole::Admin
                && role == DmChannelRole::Member
            {
                confirm_self_demotion(
                    edit_args.dangerously_confirm_demotion,
                    "DM channel",
                )?;
            }
            let member =
                upsert_member(ctx, &dm_channel_ref, user_ref, role).await?;
            let output = MemberOutput {
                dm_channel_ref: &dm_channel_ref,
                member: &member,
            };
            ctx.output(&output, || {
                println!(
                    "Updated member: {}",
                    member_label(&member, ctx.user_names())
                )
            })?;
        }

        DmMemberCommands::Kick(kick_args) => {
            let user_ref = parse_optional_user_ref_input(
                kick_args.user.as_deref(),
                ctx.strict_input,
            )?;
            check_member_input(user_ref.as_ref())?;
            if user_ref.as_ref() == Some(&account.user_ref) {
                return Err(CliError::InvalidArgument(
                    "You can't kick yourself. Use `rune dm leave` to leave \
                     the DM channel."
                        .into(),
                ));
            }
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, &kick_args.dm_channel, true)
                    .await?;
            let user_ref = match user_ref {
                Some(user_ref) => user_ref,
                None => {
                    let members = fetch_members(ctx, &dm_channel_ref).await?;
                    select_member(
                        &members,
                        Some(&account.user_ref),
                        ctx.user_names(),
                    )?
                    .user
                    .as_ref()
                }
            };
            delete_member(ctx, &dm_channel_ref, &user_ref).await?;
            ctx.message(format!("Kicked member: {user_ref}"));
        }
    }
    Ok(())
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
