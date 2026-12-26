use std::str::FromStr;

use runelink_client::requests;
use runelink_types::{
    invite::{NewServerInvite, ServerInvite, ServerInviteUpdate, Timestamp},
    server::ServerRef,
};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

use crate::{
    error::CliError,
    util::{format_timestamp, parse_optional_user_ref_input},
};

use super::{
    context::CliContext,
    members::{MemberServerArgs, resolve_server_ref},
};

#[derive(clap::Args, Debug)]
pub struct InviteArgs {
    #[clap(subcommand)]
    pub command: InviteCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum InviteCommands {
    /// Create an invite
    Create(InviteCreateArgs),
    /// List a server's invites
    List(InviteListArgs),
    /// Change when an invite expires, even if it already has
    Edit(InviteEditArgs),
    /// Stop an invite from working for good
    Revoke(InviteRefArgs),
}

#[derive(clap::Args, Debug)]
pub struct InviteCreateArgs {
    #[clap(flatten)]
    pub server: MemberServerArgs,
    /// Only let this user join, once. They must have an account already
    #[clap(long, value_name = "NAME@HOST", conflicts_with = "max_uses")]
    pub user: Option<String>,
    /// How many people can join (default: any number)
    #[clap(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub max_uses: Option<u32>,
    /// When it expires, such as 7d, 2027-01-31T12:00:00Z, or never (default:
    /// 30d if only one person can join, otherwise 90d)
    #[clap(long, value_name = "WHEN")]
    pub expires: Option<Expiry>,
}

#[derive(clap::Args, Debug)]
pub struct InviteListArgs {
    #[clap(flatten)]
    pub server: MemberServerArgs,
    /// Include invites that were revoked or have no uses left
    #[clap(long)]
    pub include_spent: bool,
    /// Only show invites that this user created, used, or was invited with
    #[clap(long, value_name = "NAME@HOST")]
    pub user: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct InviteRefArgs {
    #[clap(flatten)]
    pub server: MemberServerArgs,
    /// The code of the invite
    #[clap(long)]
    pub invite_code: String,
}

#[derive(clap::Args, Debug)]
pub struct InviteEditArgs {
    #[clap(flatten)]
    pub invite: InviteRefArgs,
    /// When it expires, such as 7d, 2027-01-31T12:00:00Z, or never
    #[clap(long, value_name = "WHEN")]
    pub expires: Expiry,
}

/// When an invite expires, or `None` for never.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expiry(Option<OffsetDateTime>);

impl FromStr for Expiry {
    type Err = &'static str;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        if input == "never" {
            return Ok(Self(None));
        }
        let days = input.strip_suffix('d').and_then(|days| days.parse().ok());
        match days {
            Some(days @ 1u32..) => OffsetDateTime::now_utc()
                .checked_add(Duration::days(days.into())),
            _ => OffsetDateTime::parse(input, &Rfc3339).ok(),
        }
        .map(|expires_at| Self(Some(expires_at)))
        .ok_or("use a number of days such as 7d, an RFC 3339 time, or never")
    }
}

fn print_invite(invite: &ServerInvite, server_ref: &ServerRef) {
    let now = OffsetDateTime::now_utc();
    println!("Invite {}", invite.code);
    if invite.revoked_at.is_some() {
        println!("    Status: revoked");
    } else if invite.is_spent() {
        println!("    Status: used");
    } else if invite.is_expired(now) {
        println!("    Status: expired");
    } else {
        println!("    Status: active");
    }
    if let Some(user_ref) = &invite.user_ref {
        println!("    For: {user_ref}");
    }
    match invite.max_uses {
        Some(max_uses) => {
            println!("    Uses: {} of {max_uses}", invite.uses.len())
        }
        None => println!("    Uses: {}", invite.uses.len()),
    }
    for invite_use in &invite.uses {
        println!(
            "        {} - {}",
            invite_use.user_ref,
            format_timestamp(invite_use.used_at)
        );
    }
    println!(
        "    Created: {} by {}",
        format_timestamp(invite.created_at),
        invite.creator
    );
    match invite.expires_at {
        Some(expires_at) => {
            println!("    Expires: {}", format_timestamp(expires_at))
        }
        None => println!("    Expires: never"),
    }
    if let Some(revoked_at) = invite.revoked_at {
        println!("    Revoked: {}", format_timestamp(revoked_at));
    } else if !invite.is_spent() {
        println!(
            "    Join with: rune server join --host {} --server-id {} \
             --invite-code {}",
            server_ref.host, server_ref.id, invite.code
        );
    }
}

pub async fn handle_invite_commands(
    ctx: &mut CliContext<'_>,
    invite_args: &InviteArgs,
) -> Result<(), CliError> {
    let api_url = ctx.home_api_url().await?;
    let access_token = ctx.get_access_token().await?;
    match &invite_args.command {
        InviteCommands::Create(create_args) => {
            let user_ref = parse_optional_user_ref_input(
                create_args.user.as_deref(),
                ctx.strict_input,
            )?;
            let server_ref =
                resolve_server_ref(ctx, &create_args.server).await?;
            let invite = requests::invites::create(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                &NewServerInvite {
                    user_ref,
                    max_uses: create_args.max_uses,
                    expires_at: create_args
                        .expires
                        .map(|Expiry(expires_at)| expires_at.map(Timestamp)),
                },
            )
            .await?;
            ctx.output(&invite, || print_invite(&invite, &server_ref))?;
        }

        InviteCommands::List(list_args) => {
            let user_ref = parse_optional_user_ref_input(
                list_args.user.as_deref(),
                ctx.strict_input,
            )?;
            let server_ref = resolve_server_ref(ctx, &list_args.server).await?;
            let mut invites = requests::invites::fetch_by_server(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                list_args.include_spent,
            )
            .await?;
            if let Some(user_ref) = &user_ref {
                invites.retain(|invite| {
                    invite.creator == *user_ref
                        || invite.user_ref.as_ref() == Some(user_ref)
                        || invite.uses.iter().any(|u| u.user_ref == *user_ref)
                });
            }
            ctx.output(&invites, || {
                if invites.is_empty() {
                    println!("No invites.");
                }
                for invite in &invites {
                    print_invite(invite, &server_ref);
                }
            })?;
        }

        InviteCommands::Edit(edit_args) => {
            let server_ref =
                resolve_server_ref(ctx, &edit_args.invite.server).await?;
            let Expiry(expires_at) = edit_args.expires;
            let invite = requests::invites::update(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                &edit_args.invite.invite_code,
                &ServerInviteUpdate { expires_at },
            )
            .await?;
            ctx.output(&invite, || print_invite(&invite, &server_ref))?;
        }

        InviteCommands::Revoke(revoke_args) => {
            let server_ref =
                resolve_server_ref(ctx, &revoke_args.server).await?;
            let invite = requests::invites::revoke(
                ctx.client,
                &api_url,
                &access_token,
                &server_ref,
                &revoke_args.invite_code,
            )
            .await?;
            ctx.output(&invite, || print_invite(&invite, &server_ref))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expiry_takes_days_times_and_never() {
        assert_eq!("never".parse(), Ok(Expiry(None)));
        assert_eq!(
            "1970-01-01T00:00:00Z".parse(),
            Ok(Expiry(Some(OffsetDateTime::UNIX_EPOCH)))
        );
        let Expiry(week) = "7d".parse().unwrap();
        let left = week.unwrap() - OffsetDateTime::now_utc();
        assert_eq!(left.whole_hours(), 7 * 24 - 1);
        for invalid in ["", "7", "0d", "-1d", "4294967295d", "tomorrow"] {
            assert!(invalid.parse::<Expiry>().is_err(), "{invalid}");
        }
    }
}
