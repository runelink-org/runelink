use runelink_client::validation::{validate_host, validate_username};
use runelink_types::{
    Host, Server, User, UserRef, channel::ServerChannel, profile::Profile,
    server::ServerPreview,
};
use std::fmt::Display;
use time::OffsetDateTime;

use crate::error::CliError;

/// Returns the prefix for a list item given an optional active value
pub fn get_prefix<T: PartialEq>(
    val: T,
    active: Option<T>,
    len: usize,
) -> &'static str {
    if len == 1 {
        return "";
    }
    let Some(active) = active else {
        return "";
    };
    if val == active { "* " } else { "  " }
}

pub fn parse_username_input(
    input: &str,
    strict: bool,
) -> Result<String, CliError> {
    let normalized = validate_username(input)
        .map_err(|error| CliError::InvalidArgument(error.to_string()))?;
    if strict && normalized != input {
        return Err(CliError::InvalidArgument(format!(
            "Username must already be normalized in strict mode: `{normalized}`"
        )));
    }
    Ok(normalized)
}

pub fn parse_host_input(input: &str, strict: bool) -> Result<Host, CliError> {
    let host = validate_host(input)
        .map_err(|error| CliError::InvalidArgument(error.to_string()))?;
    if strict && host.as_str() != input {
        return Err(CliError::InvalidArgument(format!(
            "Host must already be canonical in strict mode: `{host}`"
        )));
    }
    Ok(host)
}

pub fn parse_optional_host_input(
    input: Option<&str>,
    strict: bool,
) -> Result<Option<Host>, CliError> {
    input
        .map(|value| parse_host_input(value, strict))
        .transpose()
}

pub fn parse_user_ref_input(
    name: &str,
    host: &str,
    strict: bool,
) -> Result<UserRef, CliError> {
    Ok(UserRef::new(
        parse_username_input(name, strict)?,
        parse_host_input(host, strict)?,
    ))
}

/// Parse a `name@host` user reference from a flag.
pub fn parse_user_ref_arg(
    input: &str,
    strict: bool,
) -> Result<UserRef, CliError> {
    parse_optional_user_ref_input(Some(input), strict)?.ok_or_else(|| {
        CliError::InvalidArgument("Expected a user as NAME@HOST".into())
    })
}

/// Parse an optional `name@host` user reference, normalizing it like
/// `parse_user_ref_input`. Fails without an `@`.
pub fn parse_optional_user_ref_input(
    input: Option<&str>,
    strict: bool,
) -> Result<Option<UserRef>, CliError> {
    input
        .map(|input| {
            let (name, host) = input.split_once('@').ok_or_else(|| {
                CliError::InvalidArgument(format!(
                    "Expected a user reference as name@host: `{input}`"
                ))
            })?;
            parse_user_ref_input(name, host, strict)
        })
        .transpose()
}

/// Format a timestamp for `get` output in the local time zone, such as
/// "Oct 23, 2026, 3:12 PM EDT".
pub fn format_timestamp(timestamp: OffsetDateTime) -> String {
    jiff::Timestamp::from_nanosecond(timestamp.unix_timestamp_nanos())
        .map(|timestamp| {
            timestamp
                .to_zoned(jiff::tz::TimeZone::system())
                .strftime("%b %-d, %Y, %-I:%M %p %Z")
                .to_string()
        })
        .unwrap_or_else(|_| timestamp.to_string())
}

/// How output names users, from `--show-usernames` and `--show-hosts`.
#[derive(Clone, Copy, Debug, Default)]
pub struct UserNames {
    pub show_usernames: bool,
    /// Show the hosts of usernames. Display names never have one.
    pub show_hosts: bool,
}

impl UserNames {
    /// The user's display name, or their username if they have none.
    pub fn name(self, user: &User) -> String {
        match &user.display_name {
            Some(name) if !self.show_usernames => name.clone(),
            _ => self.username(&user.as_ref()),
        }
    }

    pub fn username(self, user_ref: &UserRef) -> String {
        if self.show_hosts {
            user_ref.to_string()
        } else {
            user_ref.name.clone()
        }
    }

    /// The user's `name@host`, after their display name if they have one, for
    /// output that says exactly who they are.
    pub fn full(self, user: &User) -> String {
        match &user.display_name {
            Some(name) if !self.show_usernames => format!("{name} ({user})"),
            _ => user.to_string(),
        }
    }

    /// The name that `profile` shows in place of the user's own, always with
    /// their `username`.
    pub fn shown_as(self, profile: &Profile, username: String) -> String {
        match &profile.display_name {
            Some(name) if !self.show_usernames => {
                format!("{name} ({username})")
            }
            _ => username,
        }
    }
}

/// Which IDs lists, prompts, and other output show, from `--show-ids` and
/// `--show-raw-ids`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ShowIds {
    #[default]
    Hide,
    Ids,
    /// The IDs of underlying resources, such as a channel's text channel.
    /// A resource without one, such as a server or category, is shown with
    /// its own ID.
    Raw,
}

impl ShowIds {
    /// The ID to show for a resource with `id`, and `raw_id` for its
    /// underlying resource, if it has one.
    pub fn pick(
        self,
        id: impl Display,
        raw_id: Option<impl Display>,
    ) -> Option<String> {
        match self {
            ShowIds::Hide => None,
            ShowIds::Ids => Some(id.to_string()),
            ShowIds::Raw => Some(match raw_id {
                Some(raw_id) => raw_id.to_string(),
                None => id.to_string(),
            }),
        }
    }

    /// `pick` for a resource that is its own underlying resource.
    pub fn own(self, id: impl Display) -> Option<String> {
        self.pick(&id, Some(&id))
    }
}

/// An edit of text that a flag of its own clears.
pub fn text_patch(
    text: &Option<String>,
    clear: bool,
) -> Option<Option<String>> {
    (clear || text.is_some()).then(|| text.clone())
}

/// Format an optional ID consistently across CLI lists.
pub fn list_label(label: impl Display, id: Option<String>) -> String {
    match id {
        Some(id) => format!("{label} [{id}]"),
        None => label.to_string(),
    }
}

/// Format a server for lists and prompts, with its optional ID and host.
pub fn server_label(
    server: &Server,
    show_ids: ShowIds,
    show_hosts: bool,
) -> String {
    hosted_label(server, &server.host, show_ids.own(server.id), show_hosts)
}

/// Format a server that the user may not be in like [`server_label`].
pub fn preview_label(
    server: &ServerPreview,
    show_ids: ShowIds,
    show_hosts: bool,
) -> String {
    hosted_label(
        &server.title,
        &server.host,
        show_ids.own(server.id),
        show_hosts,
    )
}

/// Format a channel or category for lists and prompts, with its optional ID.
pub fn channel_label(channel: &ServerChannel, show_ids: ShowIds) -> String {
    list_label(channel, show_ids.pick(channel.id, channel.raw_id()))
}

/// Format a resource for lists and prompts, with its optional owning host and
/// ID.
pub fn hosted_label(
    label: impl Display,
    host: &Host,
    id: Option<String>,
    show_hosts: bool,
) -> String {
    match (id, show_hosts) {
        (Some(id), true) => format!("{label} [{host} / {id}]"),
        (Some(id), false) => format!("{label} [{id}]"),
        (None, true) => format!("{label} [{host}]"),
        (None, false) => label.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use runelink_types::UserRole;

    #[test]
    fn hosts_only_follow_usernames() {
        let mut user = User {
            name: "alice".into(),
            host: Host::parse("example.com").unwrap(),
            display_name: Some("Alice K".into()),
            role: UserRole::User,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
            synced_at: None,
        };
        let names = |show_usernames, show_hosts| UserNames {
            show_usernames,
            show_hosts,
        };
        assert_eq!(names(false, true).name(&user), "Alice K");
        assert_eq!(names(true, true).name(&user), "alice@example.com");
        assert_eq!(
            names(false, false).full(&user),
            "Alice K (alice@example.com)"
        );
        user.display_name = None;
        assert_eq!(names(false, true).name(&user), "alice@example.com");
        assert_eq!(names(false, false).full(&user), "alice@example.com");
    }

    #[test]
    fn name_at_host_user_refs_are_normalized() {
        let user_ref = parse_optional_user_ref_input(
            Some("Alice@Example.com:7000"),
            false,
        )
        .unwrap();
        assert_eq!(user_ref.unwrap().to_string(), "alice@example.com");
        assert!(parse_optional_user_ref_input(Some("alice"), false).is_err());
    }
}
