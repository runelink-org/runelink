use runelink_client::validation::{validate_description, validate_title};
use runelink_types::metadata::{Metadata, validate_metadata};

use crate::error::{ApiError, ApiResult};

pub mod assets;
pub mod bans;
pub mod cached_state;
pub mod channels;
pub mod dm_channels;
pub mod invites;
pub mod logins;
pub mod memberships;
pub mod messages;
pub mod profiles;
pub mod reactions;
pub mod read_positions;
pub mod servers;
pub mod threads;
pub mod users;

/// Checks the title and description of a new or changed resource, where given.
fn check_text(title: Option<&str>, description: Option<&str>) -> ApiResult<()> {
    if let Some(title) = title {
        validate_title(title)
            .map_err(|error| ApiError::invalid_field("title", error))?;
    }
    if let Some(description) = description {
        validate_description(description)
            .map_err(|error| ApiError::invalid_field("description", error))?;
    }
    Ok(())
}

fn check_metadata(metadata: Option<&Metadata>) -> ApiResult<()> {
    metadata
        .map_or(Ok(()), validate_metadata)
        .map_err(|error| ApiError::invalid_field("metadata", error))
}
