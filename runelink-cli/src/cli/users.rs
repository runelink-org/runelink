use runelink_client::requests;
use runelink_types::{
    asset::{UserAssetLimitsUpdate, format_size},
    server::{ServerId, ServerRef},
    user::{UserRole, UserUpdate},
};

use crate::{
    error::CliError,
    util::{
        format_timestamp, parse_optional_user_ref_input, parse_user_ref_arg,
        text_patch,
    },
};

use super::{
    account::confirm_user_deletion,
    context::CliContext,
    limits::{LimitArg, limit_label},
};

#[derive(clap::Args, Debug)]
pub struct UserArgs {
    #[clap(subcommand)]
    pub command: UserCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum UserCommands {
    /// List a server's members, or every user your home host knows (host
    /// admins only)
    List(UserListArgs),
    /// Get a user, or your own account's user
    Get(UserGetArgs),
    /// Edit your account's user
    Edit(UserEditArgs),
    /// Delete another user on your home host (host admins only)
    Delete(UserDeleteArgs),
    /// Show how much a user of any host can upload to your home host, or
    /// change it (host admins only)
    Limits(UserLimitsArgs),
}

fn parse_limit(input: &str) -> Result<LimitArg, String> {
    LimitArg::parse(input, "default")
}

#[derive(clap::Args, Debug)]
pub struct UserLimitsArgs {
    /// The user's reference
    #[clap(long, value_name = "NAME@HOST")]
    pub user: String,
    /// The largest file they can upload, such as 500MiB, or "default"
    #[clap(long, value_name = "SIZE", value_parser = parse_limit)]
    pub max_file_size: Option<LimitArg>,
    /// The most they can upload per day, which starts at midnight UTC, such as
    /// 5GiB, or "default"
    #[clap(long, value_name = "SIZE", value_parser = parse_limit)]
    pub max_daily_upload: Option<LimitArg>,
}

#[derive(clap::Args, Debug)]
pub struct UserDeleteArgs {
    /// The user's reference
    #[clap(long, value_name = "NAME@HOST")]
    pub user: String,
    /// Delete without the confirmation prompt. Must match the user.
    #[clap(long, value_name = "NAME@HOST")]
    pub dangerously_confirm_delete: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct UserGetArgs {
    /// The user's reference (default: your account)
    #[clap(long, value_name = "NAME@HOST")]
    pub user: Option<String>,
}

#[derive(clap::Args, Debug)]
#[group(required = true, multiple = true)]
pub struct UserEditArgs {
    /// The new display name, shown instead of your username
    #[clap(long, conflicts_with = "clear_display_name")]
    pub display_name: Option<String>,
    /// Remove the display name
    #[clap(long)]
    pub clear_display_name: bool,
    /// The new bio, which anyone can see
    #[clap(long, conflicts_with = "clear_bio")]
    pub bio: Option<String>,
    /// Remove the bio
    #[clap(long)]
    pub clear_bio: bool,
}

#[derive(clap::Args, Debug)]
pub struct UserListArgs {
    /// The host of the server
    #[clap(long, requires = "server_id")]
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
            let access_token = ctx.get_access_token().await?;
            let users = if let Some(server_id) = list_args.server_id {
                let host = ctx.resource_host(list_args.host.as_deref())?;
                requests::memberships::fetch_members_by_server(
                    ctx.client,
                    &api_url,
                    &access_token,
                    &ServerRef::new(host, server_id),
                )
                .await?
                .into_iter()
                .map(|member| member.user)
                .collect()
            } else {
                requests::users::fetch_all(ctx.client, &api_url, &access_token)
                    .await?
            };
            ctx.output(&users, || {
                for user in &users {
                    println!("{}", ctx.user_names().full(user));
                }
            })?;
        }

        UserCommands::Edit(edit_args) => {
            let account = ctx.account.ok_or(CliError::MissingAccount)?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let profile = requests::users::update(
                ctx.client,
                &api_url,
                &access_token,
                &account.user_ref,
                &UserUpdate {
                    display_name: text_patch(
                        &edit_args.display_name,
                        edit_args.clear_display_name,
                    ),
                    bio: text_patch(&edit_args.bio, edit_args.clear_bio),
                },
            )
            .await?;
            ctx.output(&profile, || {
                println!(
                    "Updated user: {}",
                    ctx.user_names().full(&profile.user)
                )
            })?;
        }

        UserCommands::Delete(delete_args) => {
            let account = ctx.account.ok_or(CliError::MissingAccount)?;
            let user_ref =
                parse_user_ref_arg(&delete_args.user, ctx.strict_input)?;
            let own_account_hint =
                "To delete your own account, use `rune account delete`.";
            if user_ref == account.user_ref {
                return Err(CliError::InvalidArgument(own_account_hint.into()));
            }
            if user_ref.host != account.user_ref.host {
                return Err(CliError::NoActionPossible(format!(
                    "Host admins can only delete users on their own host: {}",
                    account.user_ref.host
                )));
            }
            let api_url = ctx.home_api_url().await?;
            // Checked before the confirmation prompt to fail early. The host
            // checks it again.
            let access_token = ctx.get_access_token().await?;
            let me = requests::users::fetch_by_ref(
                ctx.client,
                &api_url,
                Some(&access_token),
                account.user_ref.clone(),
            )
            .await?;
            if !me.user.is_admin() {
                return Err(CliError::NoActionPossible(format!(
                    "Only host admins can delete other users. \
                     {own_account_hint}"
                )));
            }
            confirm_user_deletion(
                &user_ref,
                delete_args.dangerously_confirm_delete.as_deref(),
                "user",
            )?;
            requests::users::delete(
                ctx.client,
                &api_url,
                &access_token,
                user_ref.clone(),
            )
            .await?;
            ctx.message(format!("Deleted user: {user_ref}"));
        }

        UserCommands::Limits(args) => {
            let user_ref = parse_user_ref_arg(&args.user, ctx.strict_input)?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let update = UserAssetLimitsUpdate {
                file_size: args.max_file_size.map(|limit| limit.0),
                daily_upload: args.max_daily_upload.map(|limit| limit.0),
            };
            let limits = if update == UserAssetLimitsUpdate::default() {
                requests::assets::fetch_user_limits(
                    ctx.client,
                    &api_url,
                    &access_token,
                    &user_ref,
                )
                .await?
            } else {
                requests::assets::update_user_limits(
                    ctx.client,
                    &api_url,
                    &access_token,
                    &user_ref,
                    &update,
                )
                .await?
            };
            ctx.output(&limits, || {
                println!("File size: {}", limit_label(limits.file_size));
                println!(
                    "Uploads per day: {}",
                    limit_label(limits.daily_upload)
                );
                println!(
                    "Uploaded today: {}",
                    format_size(limits.uploaded_today_bytes)
                );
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
            let fetch = requests::users::fetch_by_ref;
            let mut profile =
                fetch(ctx.client, &api_url, None, user_ref.clone()).await;
            // Most hosts answer without a login
            if let Err(runelink_client::Error::Status(status, _)) = &profile
                && *status == 401
            {
                let token = ctx.get_access_token().await?;
                profile =
                    fetch(ctx.client, &api_url, Some(&token), user_ref).await;
            }
            let profile = profile?;
            ctx.output(&profile, || {
                let user = &profile.user;
                println!("User: {}", user.as_ref());
                if let Some(display_name) = &user.display_name {
                    println!("Display name: {display_name}");
                }
                let role = match user.role {
                    UserRole::User => "user",
                    UserRole::Admin => "admin",
                };
                println!("Role: {role}");
                println!("Created: {}", format_timestamp(user.created_at));
                if user.updated_at != user.created_at {
                    println!("Updated: {}", format_timestamp(user.updated_at));
                }
                if let Some(bio) = &profile.bio {
                    println!("Bio: \"\"\"\n{bio}\n\"\"\"");
                }
            })?;
        }
    }
    Ok(())
}
