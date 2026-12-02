use runelink_client::requests;
use runelink_types::{
    server::{ServerId, ServerRef},
    user::UserRole,
};

use crate::{
    error::CliError,
    util::{
        format_timestamp, parse_optional_host_input,
        parse_optional_user_ref_input,
    },
};

use super::context::CliContext;

#[derive(clap::Args, Debug)]
pub struct UserArgs {
    #[clap(subcommand)]
    pub command: UserCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum UserCommands {
    /// List all users
    List(UserListArgs),
    /// Get a user, or your own account's user
    Get(UserGetArgs),
}

#[derive(clap::Args, Debug)]
pub struct UserGetArgs {
    /// The user's reference (default: your account)
    #[clap(long, value_name = "NAME@HOST")]
    pub user: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct UserListArgs {
    /// The host of the host
    #[clap(long)]
    pub host: Option<String>,
    /// The ID of the server
    #[clap(long)]
    pub server_id: Option<ServerId>,
}

pub async fn handle_user_commands(
    ctx: &mut CliContext<'_>,
    user_args: &UserArgs,
) -> Result<(), CliError> {
    match &user_args.command {
        UserCommands::List(list_args) => {
            let api_url = ctx.home_api_url().await?;
            let target_host = parse_optional_host_input(
                list_args.host.as_deref(),
                ctx.strict_input,
            )?;
            let users = if let Some(server_id) = list_args.server_id {
                let host = match target_host {
                    Some(host) => host,
                    None => ctx.home_host()?.clone(),
                };
                requests::memberships::fetch_members_by_server(
                    ctx.client,
                    &api_url,
                    &ServerRef::new(host, server_id),
                )
                .await?
                .into_iter()
                .map(|member| member.user)
                .collect()
            } else {
                requests::users::fetch_all(
                    ctx.client,
                    &api_url,
                    target_host.as_ref(),
                )
                .await?
            };
            ctx.output(&users, || {
                for user in &users {
                    println!("{user}");
                }
            })?;
        }

        UserCommands::Get(get_args) => {
            let user_ref = match parse_optional_user_ref_input(
                get_args.user.as_deref(),
                ctx.strict_input,
            )? {
                Some(user_ref) => user_ref,
                None => ctx
                    .account
                    .ok_or(CliError::MissingAccount)?
                    .user_ref
                    .clone(),
            };
            let api_url = ctx.home_api_url().await?;
            let user =
                requests::users::fetch_by_ref(ctx.client, &api_url, user_ref)
                    .await?;
            ctx.output(&user, || {
                println!("User: {}", user.as_ref());
                let role = match user.role {
                    UserRole::User => "user",
                    UserRole::Admin => "admin",
                };
                println!("Role: {role}");
                println!("Created: {}", format_timestamp(user.created_at));
                if user.updated_at != user.created_at {
                    println!("Updated: {}", format_timestamp(user.updated_at));
                }
            })?;
        }
    }
    Ok(())
}
