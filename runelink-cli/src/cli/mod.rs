use clap::{CommandFactory, builder::FalseyValueParser};
use clap_complete::Shell;
use context::CliContext;
use log::LevelFilter;
use reqwest::Client;

use crate::{
    error::CliError,
    output,
    storage::AppConfig,
    storage_auth::AuthCache,
    util::{ShowIds, parse_host_input, parse_optional_user_ref_input},
};

pub mod account;
pub mod attachments;
pub mod bans;
pub mod channels;
pub mod context;
pub mod dms;
pub mod input;
pub mod invites;
pub mod limits;
pub mod linked_accounts;
pub mod logins;
pub mod members;
pub mod messages;
pub mod metadata;
pub mod profiles;
pub mod read_states;
pub mod select;
pub mod servers;
pub mod threads;
pub mod users;

#[derive(clap::Parser, Debug)]
#[command(author, version, about, long_about = None)]
#[clap(name = "rune")]
#[clap(propagate_version = true)]
pub struct Cli {
    #[clap(subcommand)]
    pub command: Commands,
    /// The account to use instead of the active one
    #[clap(long, global = true, value_name = "NAME@HOST")]
    pub account: Option<String>,
    /// Disable automatic identity input normalization and fail on non-canonical values
    #[clap(long, global = true)]
    pub strict_input: bool,
    /// Fail instead of prompting when input is missing, for scripts
    #[clap(long, global = true, env = "RUNE_NON_INTERACTIVE", action = clap::ArgAction::SetTrue, value_parser = FalseyValueParser::new())]
    pub non_interactive: bool,
    /// Show hosts of servers, DMs, and usernames in lists, prompts, and confirmations
    #[clap(long, global = true, conflicts_with = "hide_hosts")]
    pub show_hosts: bool,
    /// Hide hosts in lists, prompts, and confirmations (the default)
    #[clap(long, global = true)]
    pub hide_hosts: bool,
    /// Show usernames instead of display names
    #[clap(long, global = true)]
    pub show_usernames: bool,
    /// Show full IDs in lists, prompts, and confirmations
    #[clap(long, global = true, conflicts_with_all = ["show_raw_ids", "hide_ids"])]
    pub show_ids: bool,
    /// Show raw IDs, such as text channel IDs for channels and DMs
    #[clap(long, global = true, conflicts_with = "hide_ids")]
    pub show_raw_ids: bool,
    /// Hide IDs in lists, prompts, and confirmations (the default)
    #[clap(long, global = true)]
    pub hide_ids: bool,
    /// Show all threads in lists and prompts, including archived ones and
    /// those you aren't in, except posts, which `channel posts` lists
    #[clap(long, global = true)]
    pub all_threads: bool,
    /// Print returned data as JSON instead of human-readable text
    #[clap(long, global = true, env = "RUNE_JSON", action = clap::ArgAction::SetTrue, value_parser = FalseyValueParser::new())]
    pub json: bool,
    /// Allow and remember unencrypted HTTP for a host when HTTPS is unavailable, without prompting (repeatable)
    #[clap(long, value_name = "HOST", global = true)]
    pub dangerously_allow_http: Vec<String>,
    /// Increase logging verbosity (-v, -vv, -vvv)
    #[arg(short, long, action = clap::ArgAction::Count, global = true)]
    verbose: u8,
}

#[derive(clap::Subcommand, Debug)]
pub enum Commands {
    /// Manage accounts
    Account(account::AccountArgs),
    /// Login to an account (alias for `account login`)
    Login(account::LoginArgs),
    /// Logout from an account (alias for `account logout`)
    Logout(account::LogoutArgs),
    /// Manage channels, categories, and threads
    Channel(channels::ChannelArgs),
    /// Manage direct message (DM) channels
    Dm(dms::DmArgs),
    /// Manage messages
    Message(messages::MessageArgs),
    /// See and set where you've read up to in channels and DMs
    ReadState(read_states::ReadStateArgs),
    /// Manage servers
    Server(servers::ServerArgs),
    /// Manage users
    User(users::UserArgs),
    /// Generate shell completion scripts
    Completions(CompletionsArgs),
}

#[derive(clap::Args, Debug)]
pub struct CompletionsArgs {
    #[clap(value_parser = clap::value_parser!(Shell))]
    pub shell: Shell,
}

fn init_logging(verbosity: u8) {
    let level = match verbosity {
        0 => LevelFilter::Warn,
        1 => LevelFilter::Info,
        2 => LevelFilter::Debug,
        _ => LevelFilter::Trace,
    };

    env_logger::Builder::new().filter_level(level).init();
}

pub async fn handle_cli(
    client: &Client,
    cli: &Cli,
    config: &mut AppConfig,
    auth_cache: &mut AuthCache,
) -> Result<(), CliError> {
    init_logging(cli.verbose);
    input::set_non_interactive(cli.non_interactive);
    config.http_approved_hosts = cli
        .dangerously_allow_http
        .iter()
        .map(|host| parse_host_input(host, cli.strict_input))
        .collect::<Result<_, _>>()?;
    // Clap only sees these conflicts when both come before the subcommand
    if cli.show_hosts && cli.hide_hosts {
        return Err(CliError::InvalidArgument(
            "--show-hosts and --hide-hosts can't be used together.".into(),
        ));
    }
    let show_ids = match (cli.show_ids, cli.show_raw_ids, cli.hide_ids) {
        (false, false, _) => ShowIds::Hide,
        (true, false, false) => ShowIds::Ids,
        (false, true, false) => ShowIds::Raw,
        _ => {
            return Err(CliError::InvalidArgument(
                "Only one of --show-ids, --show-raw-ids, and --hide-ids can \
                 be used."
                    .into(),
            ));
        }
    };
    let requested_account = parse_optional_user_ref_input(
        cli.account.as_deref(),
        cli.strict_input,
    )?;
    let account_owned = match &requested_account {
        Some(user_ref) => config.get_account_config(user_ref.clone()).cloned(),
        None => config.get_active_account().cloned(),
    };
    // Only logging in and creating an account take an account that isn't
    // saved yet
    let takes_new_account = matches!(
        &cli.command,
        Commands::Login(_)
            | Commands::Account(account::AccountArgs {
                command: account::AccountCommands::Login(_)
                    | account::AccountCommands::Create(_),
            })
    );
    if let Some(user_ref) = &requested_account
        && account_owned.is_none()
        && !takes_new_account
    {
        return Err(CliError::account_not_found(user_ref));
    }
    let mut ctx_owned = CliContext {
        client,
        config,
        auth_cache,
        account: account_owned.as_ref(),
        requested_account,
        strict_input: cli.strict_input,
        show_hosts: cli.show_hosts,
        show_usernames: cli.show_usernames,
        show_ids,
        all_threads: cli.all_threads,
        json: cli.json,
    };
    let ctx = &mut ctx_owned;

    match &cli.command {
        Commands::Account(args) => {
            account::handle_account_commands(ctx, &args.command).await?;
        }
        Commands::Login(args) => {
            let command = account::AccountCommands::Login(args.clone());
            account::handle_account_commands(ctx, &command).await?;
        }
        Commands::Logout(args) => {
            let command = account::AccountCommands::Logout(args.clone());
            account::handle_account_commands(ctx, &command).await?;
        }
        Commands::Channel(args) => {
            channels::handle_channel_commands(ctx, args).await?;
        }
        Commands::Dm(args) => {
            dms::handle_dm_commands(ctx, args).await?;
        }
        Commands::Message(args) => {
            messages::handle_message_commands(ctx, args).await?;
        }
        Commands::ReadState(args) => {
            read_states::handle_read_state_commands(ctx, args).await?;
        }
        Commands::Server(args) => {
            servers::handle_server_commands(ctx, args).await?;
        }
        Commands::User(args) => {
            users::handle_user_commands(ctx, args).await?;
        }
        Commands::Completions(args) => {
            let mut cmd = Cli::command();
            let cmd_name = cmd.get_name().to_string();
            // Generating straight to stdout panics when a write fails
            let mut script = Vec::new();
            clap_complete::generate(
                args.shell,
                &mut cmd,
                cmd_name,
                &mut script,
            );
            let script = String::from_utf8_lossy(&script);
            output::write(format_args!("{script}"))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }
}
