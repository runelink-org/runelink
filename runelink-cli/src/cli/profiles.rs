use runelink_client::requests;
use runelink_types::{
    channel::TextChannelOwnerRef,
    dm_channel::{DmChannelId, DmChannelRef},
    profile::{FullProfile, NewProfile, ProfileId, ProfileRef, ProfileUpdate},
    server::{ServerId, ServerRef},
};

use crate::{
    error::CliError,
    util::{list_label, text_patch},
};

use super::{context::CliContext, input::unwrap_or_prompt};

#[derive(clap::Args, Debug)]
pub struct ProfileArgs {
    #[clap(subcommand)]
    pub command: ProfileCommands,
}

#[derive(clap::Subcommand, Debug)]
pub enum ProfileCommands {
    /// Create a profile for messages in a server or group DM. It is deleted
    /// if no message uses it an hour after its last change, or any later.
    Create(ProfileCreateArgs),
    /// Get a message profile or a member's server profile
    Get(ProfileGetArgs),
    /// Edit a message profile, which changes every message that uses it
    Edit(ProfileEditArgs),
}

#[derive(clap::Args, Debug)]
#[clap(group(
    clap::ArgGroup::new("owner")
        .args(["server_id", "dm_channel_id"])
        .required(true)
))]
pub struct ProfileCreateArgs {
    /// The server whose messages can use it
    #[clap(long)]
    pub server_id: Option<ServerId>,
    /// The group DM channel whose messages can use it
    #[clap(long)]
    pub dm_channel_id: Option<DmChannelId>,
    /// The host of the server or DM channel
    #[clap(long)]
    pub host: Option<String>,
    /// The name to show in place of the sender's
    #[clap(long)]
    pub display_name: Option<String>,
    /// The bio to show in place of the sender's
    #[clap(long)]
    pub bio: Option<String>,
}

#[derive(clap::Args, Debug)]
pub struct ProfileGetArgs {
    /// The ID of the profile
    #[clap(long)]
    pub profile_id: ProfileId,
    /// The host of the profile
    #[clap(long)]
    pub host: Option<String>,
}

#[derive(clap::Args, Debug)]
#[clap(group(
    clap::ArgGroup::new("changes")
        .args(["display_name", "bio", "clear_bio"])
        .required(true)
        .multiple(true)
))]
pub struct ProfileEditArgs {
    /// The ID of the profile
    #[clap(long)]
    pub profile_id: ProfileId,
    /// The host of the profile
    #[clap(long)]
    pub host: Option<String>,
    /// The new display name
    #[clap(long)]
    pub display_name: Option<String>,
    /// The new bio
    #[clap(long, conflicts_with = "clear_bio")]
    pub bio: Option<String>,
    /// Remove the bio
    #[clap(long)]
    pub clear_bio: bool,
}

pub async fn handle_profile_commands(
    ctx: &mut CliContext<'_>,
    profile_args: &ProfileArgs,
) -> Result<(), CliError> {
    match &profile_args.command {
        ProfileCommands::Create(args) => {
            let host = ctx.resource_host(args.host.as_deref())?;
            let owner_ref: TextChannelOwnerRef =
                match (args.server_id, args.dm_channel_id) {
                    (Some(id), _) => ServerRef::new(host, id).into(),
                    (None, Some(id)) => DmChannelRef::new(host, id).into(),
                    (None, None) => unreachable!("clap requires one"),
                };
            let display_name = unwrap_or_prompt(
                args.display_name.clone(),
                "Display name",
                "--display-name",
            )?;
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let profile = requests::profiles::create(
                ctx.client,
                &api_url,
                &access_token,
                &owner_ref,
                &NewProfile {
                    display_name,
                    bio: args.bio.clone(),
                },
            )
            .await?;
            ctx.output(&profile, || {
                // Always with its ID, which sending messages with it needs
                println!("Created profile: {}", profile_label(&profile));
            })?;
        }

        ProfileCommands::Get(args) => {
            let profile_ref = ProfileRef::new(
                ctx.resource_host(args.host.as_deref())?,
                args.profile_id,
            );
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let profile = requests::profiles::fetch_by_ref(
                ctx.client,
                &api_url,
                &access_token,
                &profile_ref,
            )
            .await?;
            ctx.output(&profile, || {
                if let Some(display_name) = &profile.profile.display_name {
                    println!("Display name: {display_name}");
                }
                println!("ID: {}", profile.profile.id);
                if let Some(bio) = &profile.bio {
                    println!("Bio: \"\"\"\n{bio}\n\"\"\"");
                }
            })?;
        }

        ProfileCommands::Edit(args) => {
            let profile_ref = ProfileRef::new(
                ctx.resource_host(args.host.as_deref())?,
                args.profile_id,
            );
            let api_url = ctx.home_api_url().await?;
            let access_token = ctx.get_access_token().await?;
            let profile = requests::profiles::update(
                ctx.client,
                &api_url,
                &access_token,
                &profile_ref,
                &ProfileUpdate {
                    display_name: args.display_name.clone().map(Some),
                    bio: text_patch(&args.bio, args.clear_bio),
                },
            )
            .await?;
            ctx.output(&profile, || {
                println!("Updated profile: {}", profile_label(&profile));
            })?;
        }
    }
    Ok(())
}

fn profile_label(profile: &FullProfile) -> String {
    list_label(
        profile.profile.display_name.as_deref().unwrap_or_default(),
        Some(profile.profile.id.to_string()),
    )
}
