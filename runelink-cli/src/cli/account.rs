use runelink_client::{requests, ws::HostErrorKind};
use runelink_types::{SignupRequest, UserRef};
use serde::Serialize;
use std::time::Duration;
use time::OffsetDateTime;

use crate::{
    cli::input::{
        is_non_interactive, missing_argument, read_input_preserving_whitespace,
        read_new_password, read_secret_stdin,
    },
    error::CliError,
    storage::{AccountConfig, resolve_api_url},
    storage_auth::AccountAuth,
    util::{self, parse_user_ref_input},
};

use super::{
    context::CliContext,
    linked_accounts::{LinkedAccountCommands, handle_linked_account_commands},
    logins::{
        AppCommands, PasswordCommands, SessionCommands, TokenCommands,
        handle_app_commands, handle_password_commands, handle_session_commands,
        handle_token_commands,
    },
    select::select_inline,
};

/// How long to wait for the host when logging out
const END_SESSION_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(clap::Args, Debug)]
pub struct AccountArgs {
    #[clap(subcommand)]
    pub command: AccountCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum AccountCommands {
    /// List accounts
    List,
    /// Create a new account
    Create(CreateAccountArgs),
    /// Login to an account (store authentication tokens)
    Login(LoginArgs),
    /// Logout from an account (remove authentication tokens)
    Logout(LogoutArgs),
    /// Show the active account, or another one, and its login status
    Status(StatusArgs),
    /// Delete an account (deletes the underlying user)
    Delete(DeleteAccountArgs),
    /// Switch the active account
    Switch(SwitchArgs),
    /// Manage the account's password
    #[clap(subcommand)]
    Password(PasswordCommands),
    /// Manage API tokens, which log in without a password
    #[clap(subcommand)]
    Token(TokenCommands),
    /// Manage connected apps, such as Claude or ChatGPT
    #[clap(subcommand)]
    App(AppCommands),
    /// Manage the clients that are logged in to the account
    #[clap(subcommand)]
    Session(SessionCommands),
    /// Manage linked accounts, which this account can log in to
    #[clap(subcommand)]
    Linked(LinkedAccountCommands),
}

#[derive(clap::Args, Debug)]
pub struct SwitchArgs {
    /// Log in first when the account is logged out (the default)
    #[clap(long, conflicts_with = "no_login")]
    pub login: bool,
    /// Switch without logging in when the account is logged out
    #[clap(long)]
    pub no_login: bool,
}

#[derive(clap::Args, Debug)]
pub struct CreateAccountArgs {
    /// Read the password from the first line of stdin
    // Name and host prompts would consume stdin. Clap can't check that
    // `--account` is passed, as it is global, so the handler does.
    #[clap(long)]
    pub password_stdin: bool,
}

#[derive(clap::Args, Clone, Debug)]
pub struct LoginArgs {
    /// Read the password from the first line of stdin
    #[clap(long)]
    pub password_stdin: bool,
    /// Log in with an API token, read from the first line of stdin
    #[clap(long, conflicts_with = "password_stdin")]
    pub token_stdin: bool,
    /// Make this the active account. A login always does when there is no
    /// active account.
    #[clap(long)]
    pub switch: bool,
    /// Prompt for the host and name of an account that isn't saved yet
    // Clap can't check conflicts with the global `--account`, so the
    // handler does
    #[clap(long, conflicts_with = "existing")]
    pub new: bool,
    /// Select a saved account, even when there is an active account
    #[clap(long)]
    pub existing: bool,
}

#[derive(clap::Args, Clone, Debug)]
pub struct LogoutArgs {}

#[derive(clap::Args, Debug)]
pub struct StatusArgs {}

#[derive(clap::Args, Debug)]
pub struct DeleteAccountArgs {
    /// Delete without the confirmation prompt. Must match the account.
    #[clap(long, value_name = "NAME@HOST")]
    pub dangerously_confirm_delete: Option<String>,
}

/// An account in `account list --json`.
#[derive(Serialize)]
struct AccountListEntry<'a> {
    #[serde(flatten)]
    user_ref: &'a UserRef,
    active: bool,
}

/// The local authentication state of an account, for `--json`.
#[derive(Serialize)]
pub(super) struct AccountStatus<'a> {
    #[serde(flatten)]
    user_ref: &'a UserRef,
    active: bool,
    /// Whether credentials are stored locally. The host may still reject
    /// them.
    authenticated: bool,
    #[serde(with = "time::serde::rfc3339::option")]
    access_token_expires_at: Option<OffsetDateTime>,
    client_id: Option<&'a str>,
    scope: Option<&'a str>,
}

impl<'a> AccountStatus<'a> {
    pub(super) fn new(
        user_ref: &'a UserRef,
        auth: Option<&'a AccountAuth>,
        active: bool,
    ) -> Self {
        Self {
            user_ref,
            active,
            authenticated: auth.is_some(),
            access_token_expires_at: auth
                .and_then(|auth| auth.expires_at)
                .and_then(|t| OffsetDateTime::from_unix_timestamp(t).ok()),
            client_id: auth.and_then(|auth| auth.client_id.as_deref()),
            scope: auth.and_then(|auth| auth.scope.as_deref()),
        }
    }
}

/// Prompts for the host and name of an account. With `--non-interactive`,
/// fails naming the flags that would provide them instead.
fn read_user_ref(strict: bool) -> Result<UserRef, CliError> {
    if is_non_interactive() {
        return Err(missing_argument("--account"));
    }
    let read = |prompt: &str, field: &str| {
        read_input_preserving_whitespace(prompt)?.ok_or_else(|| {
            CliError::InvalidArgument(format!("{field} is required."))
        })
    };
    let host = read("Host: ", "Host")?;
    let name = read("Name: ", "Name")?;
    parse_user_ref_input(&name, &host, strict)
}

/// Chooses the account to log in to when there is no active account: a saved
/// account, or another one entered at prompts.
fn choose_login_account(ctx: &CliContext<'_>) -> Result<UserRef, CliError> {
    if ctx.config.accounts.is_empty() {
        return read_user_ref(ctx.strict_input);
    }
    let choices = ["Saved account", "Another account"];
    let choice =
        select_inline(&choices, "Log in to", "--account", |c| c.to_string())?
            .ok_or(CliError::Cancellation)?;
    eprintln!();
    if *choice == choices[1] {
        return read_user_ref(ctx.strict_input);
    }
    select_saved_account(ctx)
}

/// Prompts for one of the saved accounts.
fn select_saved_account(ctx: &CliContext<'_>) -> Result<UserRef, CliError> {
    if ctx.config.accounts.is_empty() {
        return Err(CliError::InvalidArgument(
            "No accounts in local config.".into(),
        ));
    }
    let account = select_inline(
        &ctx.config.accounts,
        "Select account",
        "--account",
        AccountConfig::to_string,
    )?
    .ok_or(CliError::Cancellation)?;
    eprintln!();
    Ok(account.user_ref.clone())
}

/// Confirms deleting `user_ref`, called the `kind` (such as "account"), with
/// `confirmation` from `--dangerously-confirm-delete`, or at a prompt.
pub fn confirm_user_deletion(
    user_ref: &UserRef,
    confirmation: Option<&str>,
    kind: &str,
) -> Result<(), CliError> {
    // Also accepted with the default port
    let accepted = [
        user_ref.to_string(),
        format!("{}@{}", user_ref.name, user_ref.host.authority()),
    ];
    if let Some(confirmation) = confirmation {
        if !accepted.iter().any(|a| a == confirmation) {
            return Err(CliError::InvalidArgument(format!(
                "--dangerously-confirm-delete does not match the {kind}: {}",
                accepted[0]
            )));
        }
        return Ok(());
    }
    if is_non_interactive() {
        return Err(missing_argument(&format!(
            "--dangerously-confirm-delete {}",
            accepted[0]
        )));
    }
    eprintln!(
        "This permanently deletes the {kind} {user_ref} on its home host."
    );
    let input = read_input_preserving_whitespace(&format!(
        "Type \"delete {}\" to confirm: ",
        accepted[0]
    ))?;
    if !input
        .as_deref()
        .and_then(|input| input.strip_prefix("delete "))
        .is_some_and(|input| accepted.iter().any(|a| a == input))
    {
        return Err(CliError::Cancellation);
    }
    Ok(())
}

pub async fn handle_account_commands(
    ctx: &mut CliContext<'_>,
    command: &AccountCommands,
) -> Result<(), CliError> {
    match command {
        AccountCommands::List => {
            let accounts = &ctx.config.accounts;
            let entries: Vec<_> = accounts
                .iter()
                .map(|account| AccountListEntry {
                    user_ref: &account.user_ref,
                    active: ctx.config.is_active(&account.user_ref),
                })
                .collect();
            ctx.output(&entries, || {
                if accounts.is_empty() {
                    println!("No accounts.");
                }
                for account in accounts {
                    let prefix = util::get_prefix(
                        &account.user_ref,
                        ctx.config.active_account.as_ref(),
                        accounts.len(),
                    );
                    println!("{prefix}{account}");
                }
            })?;
        }

        AccountCommands::Create(create_args) => {
            if create_args.password_stdin && ctx.requested_account.is_none() {
                return Err(CliError::InvalidArgument(
                    "--password-stdin requires --account.".into(),
                ));
            }
            let UserRef { name, host } = match ctx.requested_account.clone() {
                Some(user_ref) => user_ref,
                None => read_user_ref(ctx.strict_input)?,
            };
            let api_url =
                resolve_api_url(ctx.client, ctx.config, &host).await?;
            let password = read_new_password(create_args.password_stdin)?;
            let signup_req = SignupRequest {
                name,
                password: password.clone(),
            };
            let user =
                requests::auth::signup(ctx.client, &api_url, &signup_req)
                    .await?;
            let user_ref = user.as_ref();
            ctx.config.update(|config| {
                config.get_or_create_account_config(user_ref.clone());
            })?;
            if let Err(error) =
                ctx.login_with_password(&user_ref, Some(password)).await
            {
                eprintln!(
                    "Created account: {user}, but logging in failed. Run \
                     `rune login --account {user_ref}` to retry."
                );
                return Err(error);
            }
            ctx.output(&user, || {
                println!("Created account and logged in: {user}")
            })?;
        }

        AccountCommands::Login(login_args) => {
            if ctx.requested_account.is_some()
                && (login_args.new || login_args.existing)
            {
                return Err(CliError::InvalidArgument(
                    "--new and --existing can't be used with --account.".into(),
                ));
            }
            // Name and host prompts, and the account picker, would consume
            // stdin
            if (login_args.password_stdin || login_args.token_stdin)
                && ctx.requested_account.is_none()
                && (login_args.new
                    || login_args.existing
                    || ctx.account.is_none())
            {
                return Err(CliError::InvalidArgument(
                    "--password-stdin and --token-stdin require --account \
                     here."
                        .into(),
                ));
            }
            // Get or discover account
            let user_ref = match ctx.requested_account.clone() {
                Some(user_ref) => Some(user_ref),
                None if login_args.new => {
                    Some(read_user_ref(ctx.strict_input)?)
                }
                None if login_args.existing => Some(select_saved_account(ctx)?),
                None if ctx.account.is_none() => {
                    Some(choose_login_account(ctx)?)
                }
                None => None,
            };
            let explicit_account = user_ref.is_some();
            let account = if let Some(user_ref) = user_ref {
                // Try to find existing account in config
                if let Some(acc) =
                    ctx.config.get_account_config(user_ref.clone())
                {
                    acc
                } else {
                    // Account doesn't exist, fetch it from server
                    let api_url =
                        resolve_api_url(ctx.client, ctx.config, &user_ref.host)
                            .await?;
                    let profile = requests::users::fetch_by_ref(
                        ctx.client,
                        &api_url,
                        user_ref.clone(),
                    )
                    .await
                    .map_err(|error| match error {
                        error
                            if error
                                .is_host_error(&HostErrorKind::NotFound) =>
                        {
                            CliError::NotFound(format!(
                                "User not found: {user_ref}"
                            ))
                        }
                        error => error.into(),
                    })?;
                    ctx.config.update(|config| {
                        config.get_or_create_account_config(
                            profile.user.as_ref(),
                        );
                    })?;
                    ctx.config
                        .get_account_config(user_ref)
                        .expect("Account should exist after creation")
                }
            } else {
                ctx.account.ok_or(CliError::MissingAccount)?
            };

            let account_user_ref = account.user_ref.clone();
            let account_display = account.to_string();

            // Explicit credentials replace stored ones, which may be stale
            let already_logged_in = !login_args.password_stdin
                && !login_args.token_stdin
                && ctx.check_session(&account_user_ref).await?;
            if !already_logged_in {
                if explicit_account {
                    eprintln!("Logging in to {account_display}");
                } else {
                    eprintln!(
                        "Logging in to {account_display} \
                         (use --account to change)"
                    );
                }
                if login_args.token_stdin {
                    let token = read_secret_stdin("--token-stdin")?;
                    ctx.login_with_token(&account_user_ref, token).await?;
                } else {
                    let password = if login_args.password_stdin {
                        Some(read_secret_stdin("--password-stdin")?)
                    } else {
                        None
                    };
                    ctx.login_with_password(&account_user_ref, password)
                        .await?;
                }
            }
            ctx.config.update(|config| {
                if login_args.switch || config.get_active_account().is_none() {
                    config.active_account = Some(account_user_ref.clone());
                }
            })?;

            let status = AccountStatus::new(
                &account_user_ref,
                ctx.auth_cache.get(&account_user_ref),
                ctx.config.is_active(&account_user_ref),
            );
            let message = if already_logged_in {
                "Already logged in"
            } else {
                "Logged in successfully"
            };
            ctx.output(&status, || println!("{message}: {account_display}"))?;
        }

        AccountCommands::Logout(_) => {
            let account = ctx.account.ok_or(CliError::MissingAccount)?;

            // Logging out here still works while the host can't be reached
            match tokio::time::timeout(
                END_SESSION_TIMEOUT,
                ctx.end_session(&account.user_ref),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    eprintln!("Couldn't end the session on the host: {error}");
                }
                Err(_) => eprintln!(
                    "Couldn't end the session on the host: it didn't respond."
                ),
            }
            let mut logged_out = false;
            ctx.auth_cache.update(|auth_cache| {
                logged_out = auth_cache.remove(&account.user_ref).is_some();
            })?;
            let message = if logged_out {
                "Logged out successfully"
            } else {
                "Not logged in"
            };
            let status = AccountStatus::new(
                &account.user_ref,
                None,
                ctx.config.is_active(&account.user_ref),
            );
            ctx.output(&status, || println!("{message}: {account}"))?;
        }

        AccountCommands::Status(_) => {
            let account = ctx.account.ok_or(CliError::MissingAccount)?;

            let status = AccountStatus::new(
                &account.user_ref,
                ctx.auth_cache.get(&account.user_ref),
                ctx.config.is_active(&account.user_ref),
            );
            ctx.output(&status, || {
                if status.active {
                    println!("Account: {account} (active)");
                } else {
                    println!("Account: {account}");
                }
                if !status.authenticated {
                    println!("  Authenticated: No");
                    return;
                }
                println!("  Authenticated: Yes");
                let now = OffsetDateTime::now_utc();
                match status.access_token_expires_at {
                    None if status.client_id.is_none() => {
                        println!("  Logged in with an API token")
                    }
                    Some(expires) if expires > now => println!(
                        "  Access token expires in: {} seconds",
                        (expires - now).whole_seconds()
                    ),
                    Some(_) => println!("  Access token: Expired"),
                    None => println!("  Access token: Not cached"),
                }
                if let Some(client_id) = status.client_id {
                    println!("  Client ID: {client_id}");
                }
                if let Some(scope) = status.scope {
                    println!("  Scope: {scope}");
                }
            })?;
        }

        AccountCommands::Delete(delete_args) => {
            if ctx.config.accounts.is_empty() {
                return Err(CliError::InvalidArgument(
                    "No accounts in local config.".into(),
                ));
            }

            // `handle_cli` checked that a requested account is saved
            let user_ref = if let Some(user_ref) = ctx.requested_account.clone()
            {
                user_ref
            } else {
                let account = select_inline(
                    &ctx.config.accounts,
                    "Select account to delete",
                    "--account",
                    AccountConfig::to_string,
                )?
                .ok_or(CliError::Cancellation)?;
                eprintln!();
                account.user_ref.clone()
            };

            confirm_user_deletion(
                &user_ref,
                delete_args.dangerously_confirm_delete.as_deref(),
                "account",
            )?;

            let api_url =
                resolve_api_url(ctx.client, ctx.config, &user_ref.host).await?;
            let access_token =
                ctx.get_access_token_for(&user_ref, &api_url).await?;

            requests::users::delete(
                ctx.client,
                &api_url,
                &access_token,
                user_ref.clone(),
            )
            .await?;

            ctx.config.update(|config| {
                config.accounts.retain(|a| a.user_ref != user_ref);
                if config.active_account.as_ref() == Some(&user_ref) {
                    config.active_account = None;
                }
            })?;
            ctx.auth_cache.update(|auth_cache| {
                auth_cache.remove(&user_ref);
            })?;

            ctx.message(format!("Deleted account/user: {user_ref}"));
        }

        AccountCommands::Password(command) => {
            handle_password_commands(ctx, command).await?;
        }

        AccountCommands::App(command) => {
            handle_app_commands(ctx, command).await?;
        }

        AccountCommands::Token(command) => {
            handle_token_commands(ctx, command).await?;
        }

        AccountCommands::Session(command) => {
            handle_session_commands(ctx, command).await?;
        }

        AccountCommands::Linked(command) => {
            handle_linked_account_commands(ctx, command).await?;
        }

        AccountCommands::Switch(switch_args) => {
            // `handle_cli` checked that a requested account is saved
            let user_ref = if let Some(user_ref) = ctx.requested_account.clone()
            {
                user_ref
            } else {
                select_saved_account(ctx)?
            };
            let login = switch_args.login || !switch_args.no_login;
            if login && !ctx.check_session(&user_ref).await? {
                eprintln!("Logging in to {user_ref}");
                ctx.login_with_password(&user_ref, None).await?;
            }
            ctx.config.update(|config| {
                config.active_account = Some(user_ref.clone());
            })?;
            let status = AccountStatus::new(
                &user_ref,
                ctx.auth_cache.get(&user_ref),
                true,
            );
            ctx.output(&status, || {
                println!("Switched to account: {user_ref}")
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn alice() -> UserRef {
        UserRef::parse_subject("alice@localhost").unwrap()
    }

    #[test]
    fn account_status_json() {
        let user_ref = alice();
        let auth = AccountAuth {
            refresh_token: Some("refresh".into()),
            access_token: Some("access".into()),
            expires_at: Some(1_800_000_000),
            client_id: Some("client".into()),
            scope: None,
        };
        assert_eq!(
            serde_json::to_value(AccountStatus::new(
                &user_ref,
                Some(&auth),
                true
            ))
            .unwrap(),
            json!({
                "name": "alice",
                "host": "localhost",
                "active": true,
                "authenticated": true,
                "access_token_expires_at": "2027-01-15T08:00:00Z",
                "client_id": "client",
                "scope": null,
            })
        );
        assert_eq!(
            serde_json::to_value(AccountStatus::new(&user_ref, None, false))
                .unwrap(),
            json!({
                "name": "alice",
                "host": "localhost",
                "active": false,
                "authenticated": false,
                "access_token_expires_at": null,
                "client_id": null,
                "scope": null,
            })
        );
    }
}
