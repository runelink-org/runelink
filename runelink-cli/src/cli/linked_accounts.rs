use runelink_client::requests;
use runelink_types::{User, UserRef, login::NewLinkedAccount};

use crate::{error::CliError, util::parse_user_ref_input};

use super::{
    account::AccountStatus, context::CliContext, input::unwrap_or_prompt,
    select::select_inline,
};

#[derive(clap::Subcommand, Debug)]
pub enum LinkedAccountCommands {
    /// List the accounts linked to this one
    List,
    /// Create an account that this one can log in to without a password, such
    /// as for an agent
    Create(LinkedAccountCreateArgs),
    /// Log in to a linked account
    Login(LinkedAccountLoginArgs),
}

#[derive(clap::Args, Debug)]
pub struct LinkedAccountCreateArgs {
    /// The username of the new account
    #[clap(long)]
    pub name: Option<String>,
    /// The new account's display name, shown instead of its username
    #[clap(long)]
    pub display_name: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct LinkedAccountLoginArgs {
    /// The username of the linked account
    #[clap(long)]
    pub name: Option<String>,
    /// Make this the active account
    #[clap(long)]
    pub switch: bool,
}

/// Linked accounts are always on the same host, which can be spelled out.
fn linked_user_ref(
    ctx: &CliContext<'_>,
    input: &str,
) -> Result<UserRef, CliError> {
    let home_host = ctx.home_host()?;
    let (name, host) =
        input.split_once('@').unwrap_or((input, home_host.as_str()));
    let user_ref = parse_user_ref_input(name, host, ctx.strict_input)?;
    if user_ref.host != *home_host {
        return Err(CliError::InvalidArgument(format!(
            "Linked accounts are on the same host, {home_host}."
        )));
    }
    Ok(user_ref)
}

async fn fetch_linked_accounts(
    ctx: &mut CliContext<'_>,
) -> Result<Vec<User>, CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    Ok(requests::logins::fetch_linked_accounts(
        ctx.client,
        &api_url,
        &access_token,
    )
    .await?)
}

pub async fn handle_linked_account_commands(
    ctx: &mut CliContext<'_>,
    command: &LinkedAccountCommands,
) -> Result<(), CliError> {
    match command {
        LinkedAccountCommands::List => {
            let users = fetch_linked_accounts(ctx).await?;
            ctx.output(&users, || {
                if users.is_empty() {
                    println!("No linked accounts.");
                }
                for user in &users {
                    println!("{}", ctx.user_names().full(user));
                }
            })?;
        }

        LinkedAccountCommands::Create(args) => {
            let name = unwrap_or_prompt(args.name.clone(), "Name", "--name")?;
            let user_ref = linked_user_ref(ctx, &name)?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let user = requests::logins::create_linked_account(
                ctx.client,
                &api_url,
                &access_token,
                &NewLinkedAccount {
                    name: user_ref.name.clone(),
                    display_name: args.display_name.clone(),
                },
            )
            .await?;
            ctx.output(&user, || {
                println!(
                    "Created linked account: {}",
                    ctx.user_names().full(&user)
                )
            })?;
        }

        LinkedAccountCommands::Login(args) => {
            let users = fetch_linked_accounts(ctx).await?;
            let user_ref = match &args.name {
                Some(name) => linked_user_ref(ctx, name)?,
                None if users.is_empty() => {
                    return Err(CliError::NoActionPossible(
                        "No linked accounts.".into(),
                    ));
                }
                None => select_inline(
                    &users,
                    "Select linked account",
                    "--name",
                    |user| ctx.user_names().full(user),
                )?
                .ok_or(CliError::Cancellation)?
                .as_ref(),
            };
            if !users.iter().any(|user| user.as_ref() == user_ref) {
                return Err(CliError::NotFound(format!(
                    "Not a linked account: {user_ref}"
                )));
            }
            let already_logged_in = ctx.check_session(&user_ref).await?;
            if !already_logged_in {
                ctx.login_with_link(&user_ref).await?;
            }
            ctx.config.update(|config| {
                config.get_or_create_account_config(user_ref.clone());
                if args.switch {
                    config.active_account = Some(user_ref.clone());
                }
            })?;
            let status = AccountStatus::new(
                &user_ref,
                ctx.auth_cache.get(&user_ref),
                ctx.config.is_active(&user_ref),
            );
            let message = if already_logged_in {
                "Already logged in"
            } else {
                "Logged in successfully"
            };
            ctx.output(&status, || println!("{message}: {user_ref}"))?;
        }
    }
    Ok(())
}
