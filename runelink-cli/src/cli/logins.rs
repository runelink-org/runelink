use runelink_client::requests;
use runelink_types::login::{
    ApiTokenUpdate, Login, LoginId, LoginKind, LoginSession, LoginSessionId,
    NewApiToken, NewPassword,
};
use time::{Duration, OffsetDateTime};

use crate::{
    error::CliError,
    util::{ShowIds, format_timestamp, list_label},
};

use super::{
    context::CliContext,
    input::{read_new_password, unwrap_or_prompt},
    select::select_inline,
};

#[derive(clap::Subcommand, Debug)]
pub enum PasswordCommands {
    /// Create a password for an account without one, such as a linked account
    Create(PasswordCreateArgs),
    /// Delete a linked account's password, logging out the clients that used it
    Delete,
}

#[derive(clap::Args, Debug)]
pub struct PasswordCreateArgs {
    /// Read the password from the first line of stdin
    #[clap(long)]
    pub password_stdin: bool,
}

#[derive(clap::Subcommand, Debug)]
pub enum TokenCommands {
    /// List API tokens
    List,
    /// Create an API token, which gives full access to the account
    Create(TokenCreateArgs),
    /// Rename an API token
    Rename(TokenRenameArgs),
    /// Revoke an API token
    Revoke(TokenRevokeArgs),
}

#[derive(clap::Args, Debug)]
pub struct TokenCreateArgs {
    /// What the token is for
    #[clap(long)]
    pub name: Option<String>,
    /// Days until the token expires. It never does by default.
    #[clap(long, value_name = "DAYS", value_parser = clap::value_parser!(u16).range(1..))]
    pub expires_in_days: Option<u16>,
}

#[derive(clap::Args, Debug)]
pub struct TokenRenameArgs {
    /// The ID of the token
    #[clap(long)]
    pub token_id: Option<LoginId>,
    /// The new name
    #[clap(long)]
    pub name: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct TokenRevokeArgs {
    /// The ID of the token
    #[clap(long)]
    pub token_id: Option<LoginId>,
}

#[derive(clap::Subcommand, Debug)]
pub enum AppCommands {
    /// List connected apps
    List,
    /// Disconnect an app, logging it out
    Disconnect(AppDisconnectArgs),
}

#[derive(clap::Args, Debug)]
pub struct AppDisconnectArgs {
    /// The ID of the app's login
    #[clap(long)]
    pub app_id: Option<LoginId>,
}

#[derive(clap::Subcommand, Debug)]
pub enum SessionCommands {
    /// List the clients that are logged in
    List,
    /// Log a client out
    End(SessionEndArgs),
}

#[derive(clap::Args, Debug)]
pub struct SessionEndArgs {
    /// The ID of the session
    #[clap(long)]
    pub session_id: Option<LoginSessionId>,
}

fn login_label(login: &Login, show_ids: ShowIds) -> String {
    let name = login.name.as_deref().unwrap_or("Unnamed");
    let app = match &login.client_id {
        Some(client_id) => format!("{client_id}, "),
        None => String::new(),
    };
    let used = match login.last_used_at {
        Some(used) => format!("last used {}", format_timestamp(used)),
        None => "never used".into(),
    };
    let expires = match login.expires_at {
        Some(expires) => format!(", expires {}", format_timestamp(expires)),
        None => String::new(),
    };
    list_label(
        format!("{name} ({app}{used}{expires})"),
        show_ids.own(login.id),
    )
}

fn session_label(session: &LoginSession, show_ids: ShowIds) -> String {
    let name = session.name.as_deref().unwrap_or("Unknown client");
    let since = format_timestamp(session.created_at);
    let login = match session.login_kind {
        LoginKind::Password => "with a password",
        LoginKind::ApiToken => "with an API token",
        LoginKind::Manager => "by its manager",
        LoginKind::App => "as a connected app",
    };
    let used = match session.current {
        true => "this session".into(),
        false => {
            format!("last used {}", format_timestamp(session.last_used_at))
        }
    };
    list_label(
        format!("{name} (logged in {login} on {since}, {used})"),
        show_ids.own(session.id),
    )
}

async fn fetch_logins(
    ctx: &mut CliContext<'_>,
) -> Result<Vec<Login>, CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    Ok(
        requests::logins::fetch_all(ctx.client, &api_url, &access_token)
            .await?,
    )
}

async fn fetch_logins_of_kind(
    ctx: &mut CliContext<'_>,
    kind: LoginKind,
) -> Result<Vec<Login>, CliError> {
    let mut logins = fetch_logins(ctx).await?;
    logins.retain(|login| login.kind == kind);
    Ok(logins)
}

/// The login with the given ID, or that the user selects, among `logins`, which
/// are all of one kind.
fn select_login(
    ctx: &CliContext<'_>,
    logins: &[Login],
    login_id: Option<LoginId>,
    noun: &str,
    flag: &str,
) -> Result<LoginId, CliError> {
    if let Some(login_id) = login_id {
        return if logins.iter().any(|login| login.id == login_id) {
            Ok(login_id)
        } else {
            Err(CliError::NotFound(format!("No {noun} has ID {login_id}.")))
        };
    }
    if logins.is_empty() {
        return Err(CliError::NoActionPossible(format!("No {noun}s.")));
    }
    let selected =
        select_inline(logins, &format!("Select {noun}"), flag, |login| {
            login_label(login, ctx.show_ids)
        })?;
    Ok(selected.ok_or(CliError::Cancellation)?.id)
}

async fn delete_login(
    ctx: &mut CliContext<'_>,
    login_id: LoginId,
) -> Result<(), CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    requests::logins::delete(ctx.client, &api_url, &access_token, login_id)
        .await?;
    Ok(())
}

async fn fetch_sessions(
    ctx: &mut CliContext<'_>,
) -> Result<Vec<LoginSession>, CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    Ok(
        requests::logins::fetch_sessions(ctx.client, &api_url, &access_token)
            .await?,
    )
}

/// Removes the account's stored credentials after its own session has ended.
fn forget_session(ctx: &mut CliContext<'_>) -> Result<(), CliError> {
    let account = ctx.account.ok_or(CliError::MissingAccount)?;
    ctx.auth_cache.update(|auth_cache| {
        auth_cache.remove(&account.user_ref);
    })
}

pub async fn handle_password_commands(
    ctx: &mut CliContext<'_>,
    command: &PasswordCommands,
) -> Result<(), CliError> {
    match command {
        PasswordCommands::Create(args) => {
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let password = read_new_password(args.password_stdin)?;
            let login = requests::logins::create_password(
                ctx.client,
                &api_url,
                &access_token,
                &NewPassword { password },
            )
            .await?;
            ctx.output(&login, || println!("Created password."))?;
        }

        PasswordCommands::Delete => {
            let logins = fetch_logins(ctx).await?;
            let find = |kind| logins.iter().find(|login| login.kind == kind);
            let password = find(LoginKind::Password).ok_or_else(|| {
                CliError::NoActionPossible(
                    "The account has no password.".into(),
                )
            })?;
            if find(LoginKind::Manager).is_none() {
                return Err(CliError::NoActionPossible(
                    "Only linked accounts can be without a password.".into(),
                ));
            }
            let sessions = fetch_sessions(ctx).await?;
            delete_login(ctx, password.id).await?;
            if sessions
                .iter()
                .any(|s| s.current && s.login_kind == LoginKind::Password)
            {
                forget_session(ctx)?;
            }
            ctx.message("Deleted password.");
        }
    }
    Ok(())
}

pub async fn handle_token_commands(
    ctx: &mut CliContext<'_>,
    command: &TokenCommands,
) -> Result<(), CliError> {
    match command {
        TokenCommands::List => {
            let tokens = fetch_logins_of_kind(ctx, LoginKind::ApiToken).await?;
            ctx.output(&tokens, || {
                if tokens.is_empty() {
                    println!("No API tokens.");
                }
                for token in &tokens {
                    println!("{}", login_label(token, ctx.show_ids));
                }
            })?;
        }

        TokenCommands::Create(args) => {
            let name = unwrap_or_prompt(args.name.clone(), "Name", "--name")?;
            let expires_at = args.expires_in_days.map(|days| {
                OffsetDateTime::now_utc() + Duration::days(days.into())
            });
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let created = requests::logins::create_api_token(
                ctx.client,
                &api_url,
                &access_token,
                &NewApiToken { name, expires_at },
            )
            .await?;
            ctx.output(&created, || {
                eprintln!("Created an API token. It won't be shown again:");
                println!("{}", created.token);
            })?;
        }

        TokenCommands::Rename(args) => {
            let tokens = fetch_logins_of_kind(ctx, LoginKind::ApiToken).await?;
            let token_id = select_login(
                ctx,
                &tokens,
                args.token_id,
                "API token",
                "--token-id",
            )?;
            let name =
                unwrap_or_prompt(args.name.clone(), "New name", "--name")?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let token = requests::logins::update_api_token(
                ctx.client,
                &api_url,
                &access_token,
                token_id,
                &ApiTokenUpdate { name },
            )
            .await?;
            ctx.output(&token, || {
                let label = login_label(&token, ctx.show_ids);
                println!("Updated API token: {label}");
            })?;
        }

        TokenCommands::Revoke(args) => {
            let tokens = fetch_logins_of_kind(ctx, LoginKind::ApiToken).await?;
            let token_id = select_login(
                ctx,
                &tokens,
                args.token_id,
                "API token",
                "--token-id",
            )?;
            delete_login(ctx, token_id).await?;
            ctx.message("Revoked API token.");
        }
    }
    Ok(())
}

pub async fn handle_app_commands(
    ctx: &mut CliContext<'_>,
    command: &AppCommands,
) -> Result<(), CliError> {
    let apps = fetch_logins_of_kind(ctx, LoginKind::App).await?;
    match command {
        AppCommands::List => {
            ctx.output(&apps, || {
                if apps.is_empty() {
                    println!("No connected apps.");
                }
                for app in &apps {
                    println!("{}", login_label(app, ctx.show_ids));
                }
            })?;
        }

        AppCommands::Disconnect(args) => {
            let app_id = select_login(
                ctx,
                &apps,
                args.app_id,
                "connected app",
                "--app-id",
            )?;
            delete_login(ctx, app_id).await?;
            ctx.message("Disconnected app.");
        }
    }
    Ok(())
}

pub async fn handle_session_commands(
    ctx: &mut CliContext<'_>,
    command: &SessionCommands,
) -> Result<(), CliError> {
    match command {
        SessionCommands::List => {
            let sessions = fetch_sessions(ctx).await?;
            ctx.output(&sessions, || {
                if sessions.is_empty() {
                    println!("No sessions.");
                }
                for session in &sessions {
                    println!("{}", session_label(session, ctx.show_ids));
                }
            })?;
        }

        SessionCommands::End(args) => {
            let sessions = fetch_sessions(ctx).await?;
            let session_id = match args.session_id {
                Some(session_id) => session_id,
                None => {
                    if sessions.is_empty() {
                        return Err(CliError::NoActionPossible(
                            "No sessions.".into(),
                        ));
                    }
                    select_inline(
                        &sessions,
                        "Select session",
                        "--session-id",
                        |session| session_label(session, ctx.show_ids),
                    )?
                    .ok_or(CliError::Cancellation)?
                    .id
                }
            };
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            requests::logins::delete_session(
                ctx.client,
                &api_url,
                &access_token,
                session_id,
            )
            .await?;
            if sessions.iter().any(|s| s.current && s.id == session_id) {
                forget_session(ctx)?;
            }
            ctx.message("Ended session.");
        }
    }
    Ok(())
}
