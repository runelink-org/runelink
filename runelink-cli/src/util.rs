use runelink_client::validation::{validate_host, validate_username};
use runelink_types::{Host, Server, ServerMembership, UserRef};
use std::{collections::HashMap, fmt::Display};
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

pub fn group_memberships_by_host<'a>(
    memberships: &'a Vec<ServerMembership>,
) -> HashMap<&'a str, Vec<&'a ServerMembership>> {
    let mut map = HashMap::<&'a str, Vec<&'a ServerMembership>>::new();
    for membership in memberships {
        let host = membership.server.host.as_str();
        map.entry(host).or_default().push(membership);
    }
    map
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

/// Format an optional full ID consistently across CLI lists.
pub fn list_label(
    label: impl Display,
    id: impl Display,
    show_ids: bool,
) -> String {
    if show_ids {
        format!("{label} [{id}]")
    } else {
        label.to_string()
    }
}

/// Format a server for lists and prompts, with its optional full ID and
/// host.
pub fn server_label(
    server: &Server,
    show_ids: bool,
    show_hosts: bool,
) -> String {
    hosted_label(server, &server.host, server.id, show_ids, show_hosts)
}

/// Format a resource for lists and prompts, with its optional owning host and
/// full ID.
pub fn hosted_label(
    label: impl Display,
    host: &Host,
    id: impl Display,
    show_ids: bool,
    show_hosts: bool,
) -> String {
    match (show_ids, show_hosts) {
        (true, true) => format!("{label} [{host} / {id}]"),
        (true, false) => format!("{label} [{id}]"),
        (false, true) => format!("{label} [{host}]"),
        (false, false) => label.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
