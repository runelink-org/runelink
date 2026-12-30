use runelink_client::requests;
use runelink_types::{
    ServerMember,
    dm_channel::DmChannelRole,
    profile::ProfileUpdate,
    server::{
        NewServerMembership, ServerId, ServerMembershipUpdate, ServerRef,
        ServerRole,
    },
    user::UserRef,
};
use serde::Serialize;

use crate::{
    error::CliError,
    util::{
        UserNames, format_timestamp, parse_optional_user_ref_input,
        parse_user_ref_arg, text_patch,
    },
};

use super::{
    context::CliContext,
    input::{confirm, is_non_interactive, missing_argument},
    select::{ServerSelectionType, get_server_selection, select_inline},
};

#[derive(clap::Args, Debug)]
pub struct MemberArgs {
    #[clap(subcommand)]
    pub command: MemberCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum MemberCommands {
    /// List a server's members
    List(MemberServerArgs),
    /// Get a server member
    Get(MemberGetArgs),
    /// Add a user to a server, for host admins. The server and user must be on
    /// the admin's host.
    Add(MemberAddArgs),
    /// Change a server member's role
    Edit(MemberEditArgs),
    /// Edit how a server shows you in place of your own profile
    EditProfile(MemberEditProfileArgs),
    /// Remove a member from a server
    Kick(MemberRefArgs),
}

#[derive(clap::Args, Debug)]
pub struct MemberServerArgs {
    /// The ID of the server
    #[clap(long)]
    pub server_id: Option<ServerId>,
    /// The host of the server
    #[clap(long, requires = "server_id")]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct MemberRefArgs {
    #[clap(flatten)]
    pub server: MemberServerArgs,
    /// The member's user reference
    #[clap(long, value_name = "NAME@HOST")]
    pub user: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct MemberGetArgs {
    #[clap(flatten)]
    pub member: MemberRefArgs,
    /// Show the server's title, host, and ID
    #[clap(long)]
    pub show_server: bool,
}

#[derive(clap::Args, Debug)]
pub struct MemberAddArgs {
    #[clap(flatten)]
    pub server: MemberServerArgs,
    /// The user to add
    #[clap(long, value_name = "NAME@HOST")]
    pub user: String,
}

#[derive(clap::Args, Debug)]
pub struct MemberEditArgs {
    #[clap(flatten)]
    pub member: MemberRefArgs,
    /// The member's new role
    #[clap(long, value_enum)]
    pub role: Option<RoleArg>,
    /// Demote yourself without the confirmation prompt
    #[clap(long)]
    pub dangerously_confirm_demotion: bool,
}

#[derive(clap::Args, Debug)]
#[clap(group(
    clap::ArgGroup::new("changes")
        .args(["display_name", "clear_display_name", "bio", "clear_bio"])
        .required(true)
        .multiple(true)
))]
pub struct MemberEditProfileArgs {
    #[clap(flatten)]
    pub server: MemberServerArgs,
    /// The display name to show in the server
    #[clap(long, conflicts_with = "clear_display_name")]
    pub display_name: Option<String>,
    /// Go back to your own display name
    #[clap(long)]
    pub clear_display_name: bool,
    /// The bio to show in the server
    #[clap(long, conflicts_with = "clear_bio")]
    pub bio: Option<String>,
    /// Go back to your own bio
    #[clap(long)]
    pub clear_bio: bool,
}

#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub enum RoleArg {
    Member,
    Admin,
}

impl From<RoleArg> for ServerRole {
    fn from(role: RoleArg) -> Self {
        match role {
            RoleArg::Member => ServerRole::Member,
            RoleArg::Admin => ServerRole::Admin,
        }
    }
}

impl From<RoleArg> for DmChannelRole {
    fn from(role: RoleArg) -> Self {
        match role {
            RoleArg::Member => DmChannelRole::Member,
            RoleArg::Admin => DmChannelRole::Admin,
        }
    }
}

/// A server member in `server member` output.
#[derive(Serialize)]
struct MemberOutput<'a> {
    server_ref: &'a ServerRef,
    #[serde(flatten)]
    member: &'a ServerMember,
}

fn member_label(member: &ServerMember, user_names: UserNames) -> String {
    let user = match &member.profile {
        Some(profile) if profile.display_name.is_some() => {
            user_names.shown_as(profile, member.user.to_string())
        }
        _ => user_names.full(&member.user),
    };
    match member.role {
        ServerRole::Admin => format!("{user} - admin"),
        ServerRole::Member => user,
    }
}

/// The server that `args` name, or one the user selects from their servers.
pub(super) async fn resolve_server_ref(
    ctx: &mut CliContext<'_>,
    args: &MemberServerArgs,
) -> Result<ServerRef, CliError> {
    Ok(match args.server_id {
        Some(server_id) => {
            ServerRef::new(ctx.resource_host(args.host.as_deref())?, server_id)
        }
        None => get_server_selection(
            ctx,
            ServerSelectionType::MemberOnly,
            "--server-id",
        )
        .await?
        .to_ref(),
    })
}

/// Interactively select one of the server's members other than `excluded`.
async fn select_member(
    ctx: &CliContext<'_>,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    excluded: Option<&UserRef>,
) -> Result<ServerMember, CliError> {
    if is_non_interactive() {
        return Err(missing_argument("--user"));
    }
    let mut members = requests::memberships::fetch_members_by_server(
        ctx.client,
        api_url,
        access_token,
        server_ref,
    )
    .await?;
    members.retain(|m| excluded.is_none_or(|e| m.user.as_ref() != *e));
    if members.is_empty() {
        return Err(CliError::NoActionPossible(
            "No applicable members.".into(),
        ));
    }
    let member = select_inline(&members, "Select member", "--user", |m| {
        member_label(m, ctx.user_names())
    })?
    .ok_or(CliError::Cancellation)?;
    eprintln!();
    Ok(member.clone())
}

/// The member that `user_ref` names, or one the user selects.
async fn resolve_member(
    ctx: &CliContext<'_>,
    api_url: &str,
    access_token: &str,
    server_ref: &ServerRef,
    user_ref: Option<UserRef>,
) -> Result<ServerMember, CliError> {
    match user_ref {
        Some(user_ref) => {
            Ok(requests::memberships::fetch_member_by_user_and_server(
                ctx.client,
                api_url,
                access_token,
                server_ref,
                user_ref,
            )
            .await?)
        }
        None => {
            select_member(ctx, api_url, access_token, server_ref, None).await
        }
    }
}

/// Confirms demoting yourself in the `resource`, such as "server".
pub(super) fn confirm_self_demotion(
    confirmed: bool,
    resource: &str,
) -> Result<(), CliError> {
    if confirmed {
        return Ok(());
    }
    if is_non_interactive() {
        return Err(missing_argument("--dangerously-confirm-demotion"));
    }
    eprintln!(
        "You will lose your admin permissions for this {resource} after \
         demoting yourself."
    );
    if !confirm("Remove your admin role?")? {
        return Err(CliError::Cancellation);
    }
    Ok(())
}

pub async fn handle_member_commands(
    ctx: &mut CliContext<'_>,
    member_args: &MemberArgs,
) -> Result<(), CliError> {
    match &member_args.command {
        MemberCommands::List(list_args) => {
            let api_url = ctx.home_api_url().await?;
            let server_ref = resolve_server_ref(ctx, list_args).await?;
            let access_token = ctx.get_access_token().await?;
            let members = requests::memberships::fetch_members_by_server(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
            )
            .await?;
            let output: Vec<_> = members
                .iter()
                .map(|member| MemberOutput {
                    server_ref: &server_ref,
                    member,
                })
                .collect();
            ctx.output(&output, || {
                for member in &members {
                    println!("{}", member_label(member, ctx.user_names()));
                }
            })?;
        }

        MemberCommands::Get(get_args) => {
            let user_ref = parse_optional_user_ref_input(
                get_args.member.user.as_deref(),
                ctx.strict_input,
            )?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let server_ref =
                resolve_server_ref(ctx, &get_args.member.server).await?;
            let member = resolve_member(
                ctx,
                &api_url,
                &access_token,
                &server_ref,
                user_ref,
            )
            .await?;
            let server = if get_args.show_server && !ctx.json {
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
            let output = MemberOutput {
                server_ref: &server_ref,
                member: &member,
            };
            ctx.output(&output, || {
                println!("User: {}", ctx.user_names().full(&member.user));
                let role = match member.role {
                    ServerRole::Admin => "admin",
                    ServerRole::Member => "member",
                };
                if let Some(profile) = &member.profile {
                    if let Some(name) = &profile.display_name {
                        println!("Name in the server: {name}");
                    }
                    println!("Server profile ID: {}", profile.id);
                }
                println!("Role: {role}");
                println!("Joined: {}", format_timestamp(member.joined_at));
                if member.updated_at != member.joined_at {
                    println!(
                        "Updated: {}",
                        format_timestamp(member.updated_at)
                    );
                }
                if let Some(server) = &server {
                    println!("Server: {}", server.title);
                    println!("Host: {}", server.host);
                    println!("Server ID: {}", server.id);
                }
            })?;
        }

        MemberCommands::Add(add_args) => {
            let account = ctx.account.ok_or(CliError::MissingAccount)?;
            let host = account.user_ref.host.clone();
            let user_ref =
                parse_user_ref_arg(&add_args.user, ctx.strict_input)?;
            if user_ref.host != host {
                return Err(CliError::NoActionPossible(format!(
                    "Host admins can only add users on their own host: {host}"
                )));
            }
            let api_url = ctx.home_api_url().await?;
            // Checked before the server picker to fail early
            let access_token = ctx.get_access_token().await?;
            let me = requests::users::fetch_by_ref(
                ctx.client,
                &api_url,
                Some(&access_token),
                account.user_ref.clone(),
            )
            .await?;
            if !me.user.is_admin() {
                return Err(CliError::NoActionPossible(
                    "Only host admins can add members.".into(),
                ));
            }
            let server_ref = match add_args.server.server_id {
                Some(server_id) => ServerRef::new(
                    ctx.resource_host(add_args.server.host.as_deref())?,
                    server_id,
                ),
                None => get_server_selection(
                    ctx,
                    ServerSelectionType::All { host: &host },
                    "--server-id",
                )
                .await?
                .to_ref(),
            };
            if server_ref.host != host {
                return Err(CliError::NoActionPossible(format!(
                    "Host admins can only add members to servers on their own \
                     host: {host}"
                )));
            }
            let access_token = ctx.get_access_token().await?;
            let membership = requests::memberships::create(
                ctx.client,
                &api_url,
                &access_token,
                &NewServerMembership {
                    user_ref,
                    server_ref: server_ref.clone(),
                    invite_code: None,
                },
            )
            .await?;
            let server_title = membership.server.title.clone();
            let member = ServerMember::from(membership);
            let output = MemberOutput {
                server_ref: &server_ref,
                member: &member,
            };
            ctx.output(&output, || {
                println!(
                    "Added member to {server_title}: {}",
                    member_label(&member, ctx.user_names())
                )
            })?;
        }

        MemberCommands::Edit(edit_args) => {
            let account = ctx.account.ok_or(CliError::MissingAccount)?;
            let user_ref = parse_optional_user_ref_input(
                edit_args.member.user.as_deref(),
                ctx.strict_input,
            )?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let server_ref =
                resolve_server_ref(ctx, &edit_args.member.server).await?;
            // Fetched for the member's current role
            let member = resolve_member(
                ctx,
                &api_url,
                &access_token,
                &server_ref,
                user_ref,
            )
            .await?;
            let role = match edit_args.role {
                Some(role) => role.into(),
                None => {
                    let role = *select_inline(
                        &[ServerRole::Member, ServerRole::Admin],
                        "Select role",
                        "--role",
                        |role| {
                            let name = match role {
                                ServerRole::Member => "member",
                                ServerRole::Admin => "admin",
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
            let user_ref = UserRef::from(member.user);
            if user_ref == account.user_ref
                && member.role == ServerRole::Admin
                && role == ServerRole::Member
            {
                confirm_self_demotion(
                    edit_args.dangerously_confirm_demotion,
                    "server",
                )?;
            }
            let membership = requests::memberships::update(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                &user_ref,
                &ServerMembershipUpdate { role },
            )
            .await?;
            let member = ServerMember::from(membership);
            let output = MemberOutput {
                server_ref: &server_ref,
                member: &member,
            };
            ctx.output(&output, || {
                println!(
                    "Updated member: {}",
                    member_label(&member, ctx.user_names())
                )
            })?;
        }

        MemberCommands::EditProfile(edit_args) => {
            let account = ctx.account.ok_or(CliError::MissingAccount)?;
            let api_url = ctx.home_api_url().await?;
            let server_ref = resolve_server_ref(ctx, &edit_args.server).await?;
            let access_token = ctx.get_access_token().await?;
            let membership = requests::memberships::update_profile(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                &account.user_ref,
                &ProfileUpdate {
                    display_name: text_patch(
                        &edit_args.display_name,
                        edit_args.clear_display_name,
                    ),
                    bio: text_patch(&edit_args.bio, edit_args.clear_bio),
                },
            )
            .await?;
            let member = ServerMember::from(membership);
            let output = MemberOutput {
                server_ref: &server_ref,
                member: &member,
            };
            ctx.output(&output, || {
                println!(
                    "Updated server profile: {}",
                    member_label(&member, ctx.user_names())
                )
            })?;
        }

        MemberCommands::Kick(kick_args) => {
            let account = ctx.account.ok_or(CliError::MissingAccount)?;
            let user_ref = parse_optional_user_ref_input(
                kick_args.user.as_deref(),
                ctx.strict_input,
            )?;
            if user_ref.as_ref() == Some(&account.user_ref) {
                return Err(CliError::InvalidArgument(
                    "You can't kick yourself. Use `rune server leave` to \
                     leave the server."
                        .into(),
                ));
            }
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let server_ref = resolve_server_ref(ctx, &kick_args.server).await?;
            let user_ref = match user_ref {
                Some(user_ref) => user_ref,
                None => select_member(
                    ctx,
                    &api_url,
                    &access_token,
                    &server_ref,
                    Some(&account.user_ref),
                )
                .await?
                .user
                .into(),
            };
            requests::memberships::delete(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                user_ref.clone(),
            )
            .await?;
            ctx.message(format!("Kicked member: {user_ref}"));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn member_output_has_the_server_ref_and_full_member() {
        let user: runelink_types::User =
            serde_json::from_value(serde_json::json!({
                "name": "alice",
                "host": "example.com",
                "role": "user",
                "created_at": "2026-01-01T00:00:00Z",
                "updated_at": "2026-01-01T00:00:00Z",
                "synced_at": null,
            }))
            .unwrap();
        let member = ServerMember {
            user,
            profile: None,
            role: ServerRole::Admin,
            joined_at: time::OffsetDateTime::UNIX_EPOCH,
            updated_at: time::OffsetDateTime::UNIX_EPOCH,
        };
        let server_ref =
            ServerRef::new("example.com".parse().unwrap(), ServerId::new());
        let output = serde_json::to_value(MemberOutput {
            server_ref: &server_ref,
            member: &member,
        })
        .unwrap();
        let mut keys: Vec<_> = output.as_object().unwrap().keys().collect();
        keys.sort();
        assert_eq!(
            keys,
            ["joined_at", "role", "server_ref", "updated_at", "user"]
        );
        assert_eq!(
            output["server_ref"],
            serde_json::to_value(&server_ref).unwrap()
        );
        assert_eq!(output["user"]["name"], "alice");
        assert_eq!(output["role"], "admin");
    }
}
