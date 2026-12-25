use runelink_client::requests;
use runelink_types::ban::ServerBanTarget;

use crate::{
    error::CliError,
    util::{format_timestamp, parse_host_input, parse_user_ref_arg},
};

use super::{
    context::CliContext,
    members::{MemberServerArgs, resolve_server_ref},
};

#[derive(clap::Args, Debug)]
pub struct BanArgs {
    #[clap(subcommand)]
    pub command: BanCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum BanCommands {
    /// Keep a user, or everyone on a host, out of a server. Removes those who
    /// are already members.
    Add(BanTargetArgs),
    /// List a server's bans
    List(MemberServerArgs),
    /// Let a banned user or host join again
    Remove(BanTargetArgs),
}

#[derive(clap::Args, Debug)]
pub struct BanTargetArgs {
    #[clap(flatten)]
    pub server: MemberServerArgs,
    #[clap(flatten)]
    pub target: TargetArgs,
}

#[derive(clap::Args, Debug)]
#[group(required = true, multiple = false)]
pub struct TargetArgs {
    /// The banned user
    #[clap(long, value_name = "NAME@HOST")]
    pub user: Option<String>,
    /// The banned host
    #[clap(long, value_name = "HOST")]
    pub all_on_host: Option<String>,
}

impl TargetArgs {
    fn parse(&self, strict: bool) -> Result<ServerBanTarget, CliError> {
        if let Some(user) = &self.user {
            let user_ref = parse_user_ref_arg(user, strict)?;
            return Ok(ServerBanTarget {
                host: user_ref.host,
                user_name: Some(user_ref.name),
            });
        }
        let host = self.all_on_host.as_deref().unwrap_or_default();
        Ok(ServerBanTarget {
            host: parse_host_input(host, strict)?,
            user_name: None,
        })
    }
}

fn target_label(target: &ServerBanTarget) -> String {
    match &target.user_name {
        Some(name) => format!("{name}@{}", target.host),
        None => format!("everyone on {}", target.host),
    }
}

pub async fn handle_ban_commands(
    ctx: &mut CliContext<'_>,
    ban_args: &BanArgs,
) -> Result<(), CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    match &ban_args.command {
        BanCommands::Add(add_args) => {
            let target = add_args.target.parse(ctx.strict_input)?;
            let server_ref = resolve_server_ref(ctx, &add_args.server).await?;
            let ban = requests::bans::create(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                &target,
            )
            .await?;
            ctx.output(&ban, || {
                println!("Banned {}", target_label(&ban.target))
            })?;
        }

        BanCommands::List(server_args) => {
            let server_ref = resolve_server_ref(ctx, server_args).await?;
            let bans = requests::bans::fetch_by_server(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
            )
            .await?;
            ctx.output(&bans, || {
                if bans.is_empty() {
                    println!("No bans.");
                }
                for ban in &bans {
                    println!(
                        "{} - {} by {}",
                        target_label(&ban.target),
                        format_timestamp(ban.created_at),
                        ban.creator
                    );
                }
            })?;
        }

        BanCommands::Remove(remove_args) => {
            let target = remove_args.target.parse(ctx.strict_input)?;
            let server_ref =
                resolve_server_ref(ctx, &remove_args.server).await?;
            requests::bans::delete(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                &target,
            )
            .await?;
            ctx.message(format!("Unbanned {}", target_label(&target)));
        }
    }
    Ok(())
}
