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
        format_timestamp, hosted_label, parse_optional_host_input,
        parse_optional_user_ref_input,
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
    #[clap(long, conflicts_with = "show_raw_ids")]
    pub show_ids: bool,
    /// Show the ID of the underlying text channel instead
    #[clap(long)]
    pub show_raw_ids: bool,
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

/// A user in a DM channel's name: their name, or `name@host` with hosts shown.
fn user_name(user_ref: &UserRef, show_hosts: bool) -> String {
    if show_hosts {
        user_ref.to_string()
    } else {
        user_ref.name.clone()
    }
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
    show_hosts: bool,
) -> String {
    if let DmChannelContent::OneToOne { user_refs } = &dm_channel.content {
        return user_name(other_user(user_refs, me), show_hosts);
    }
    if let Some(title) = group_title(dm_channel) {
        return title.to_string();
    }
    if let Some(names) = other_member_names(members, me, show_hosts) {
        return names;
    }
    // Listed members include `me`
    if members.is_empty() {
        "Group DM".into()
    } else {
        format!("{}'s Group", user_name(me, show_hosts))
    }
}

/// The names of a group's members other than `me`, admins first and then by
/// name, if it has any.
fn other_member_names(
    members: &[DmChannelMember],
    me: &UserRef,
    show_hosts: bool,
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
            member.user.name.to_lowercase(),
        )
    });
    Some(
        others
            .iter()
            .map(|member| user_name(&member.user.as_ref(), show_hosts))
            .collect::<Vec<_>>()
            .join(", "),
    )
}

/// `dm_channel_name` for the account, fetching an untitled group's members to
/// name it for them. Without them, such as when the DM channel's host is
/// unreachable, the group gets the generic name.
async fn fetch_dm_channel_name(
    ctx: &mut CliContext<'_>,
    dm_channel: &DmChannel,
) -> Result<String, CliError> {
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    let members = match dm_channel.content {
        DmChannelContent::Group { .. } if group_title(dm_channel).is_none() => {
            fetch_members(ctx, &dm_channel.to_ref())
                .await
                .unwrap_or_default()
        }
        _ => Vec::new(),
    };
    Ok(dm_channel_name(
        dm_channel,
        &account.user_ref,
        &members,
        ctx.show_hosts,
    ))
}

/// A DM channel's name for lists and prompts, with its optional owning host
/// and `id`, such as its full ID.
async fn dm_channel_label(
    ctx: &mut CliContext<'_>,
    dm_channel: &DmChannel,
    id: Option<String>,
) -> Result<String, CliError> {
    let name = fetch_dm_channel_name(ctx, dm_channel).await?;
    Ok(hosted_label(
        name,
        &dm_channel.host,
        id.as_deref().unwrap_or_default(),
        id.is_some(),
        ctx.show_hosts,
    ))
}

/// `dm_channel_label`, skipped with `--json`, which doesn't print it.
async fn human_label(
    ctx: &mut CliContext<'_>,
    dm_channel: &DmChannel,
    id: Option<String>,
) -> Result<String, CliError> {
    if ctx.json {
        return Ok(String::new());
    }
    dm_channel_label(ctx, dm_channel, id).await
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
    let mut choices = Vec::with_capacity(memberships.len());
    for membership in &memberships {
        let label = dm_channel_label(ctx, &membership.dm_channel, None).await?;
        choices.push((membership, label));
    }
    let (membership, _) = select_inline(
        &choices,
        "Select DM channel",
        "--dm-channel-id",
        |(_, label)| label.clone(),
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
            let mut labels = Vec::with_capacity(memberships.len());
            for membership in &memberships {
                let dm_channel = &membership.dm_channel;
                let id = if list_args.show_raw_ids {
                    Some(format!("text:{}", dm_channel.text_channel_id))
                } else {
                    list_args.show_ids.then(|| dm_channel.id.to_string())
                };
                labels.push(human_label(ctx, dm_channel, id).await?);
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
            let label =
                human_label(ctx, &dm_channel, Some(dm_channel.id.to_string()))
                    .await?;
            ctx.output(&dm_channel, || {
                println!("Created DM channel: {label}")
            })?;
        }

        DmCommands::Get(get_args) => {
            let dm_channel_ref = resolve_dm_channel_ref(ctx, get_args).await?;
            let dm_channel = fetch_dm_channel(ctx, &dm_channel_ref).await?;
            let heading = match &dm_channel.content {
                _ if ctx.json => String::new(),
                DmChannelContent::OneToOne { user_refs } => format!(
                    "User: {}",
                    other_user(user_refs, &account.user_ref)
                ),
                DmChannelContent::Group { .. } => {
                    match group_title(&dm_channel) {
                        Some(title) => format!("Title: {title}"),
                        None => {
                            let members =
                                fetch_members(ctx, &dm_channel_ref).await?;
                            match other_member_names(
                                &members,
                                &account.user_ref,
                                ctx.show_hosts,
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
            let label = human_label(ctx, &dm_channel, None).await?;
            ctx.output(&dm_channel, || {
                println!("Updated DM channel: {label}")
            })?;
        }

        DmCommands::Members(members_args) => {
            let dm_channel_ref =
                resolve_dm_channel_ref(ctx, members_args).await?;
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
