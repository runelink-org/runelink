use runelink_types::host::Host;
use std::{error::Error, fmt, str::FromStr};
use time::{Duration, OffsetDateTime, format_description::well_known::Rfc3339};

pub const MAX_USERNAME_LENGTH: usize = 32;
pub const MAX_LOGIN_NAME_LENGTH: usize = 100;
/// In characters, like the limits below, for every kind of resource.
pub const MAX_TITLE_LENGTH: usize = 200;
pub const MAX_DESCRIPTION_LENGTH: usize = 4_000;
pub const MAX_MESSAGE_LENGTH: usize = 10_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationError {
    UsernameEmpty,
    UsernameTooLong,
    InvalidLoginName,
    InvalidHost,
    TitleEmpty,
    TitleTooLong,
    DescriptionTooLong,
    MessageTooLong,
    NullCharacter,
}

impl fmt::Display for ValidationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UsernameEmpty => write!(f, "Username cannot be empty."),
            Self::UsernameTooLong => write!(
                f,
                "Username cannot be longer than {MAX_USERNAME_LENGTH} characters."
            ),
            Self::InvalidLoginName => write!(
                f,
                "Expected a name of 1 to {MAX_LOGIN_NAME_LENGTH} printable characters."
            ),
            // Without the input, since a pasted URL may hold credentials
            Self::InvalidHost => write!(
                f,
                "Expected a host name or IP address, with an optional port."
            ),
            Self::TitleEmpty => write!(f, "Titles cannot be empty."),
            Self::TitleTooLong => write!(
                f,
                "Titles cannot be longer than {MAX_TITLE_LENGTH} characters."
            ),
            Self::DescriptionTooLong => write!(
                f,
                "Descriptions cannot be longer than {MAX_DESCRIPTION_LENGTH} characters."
            ),
            Self::MessageTooLong => write!(
                f,
                "Messages cannot be longer than {MAX_MESSAGE_LENGTH} characters."
            ),
            Self::NullCharacter => {
                write!(f, "Text cannot contain null characters.")
            }
        }
    }
}

impl Error for ValidationError {}

pub fn normalize_username(input: &str) -> String {
    let mut normalized = String::new();
    let mut pending_dash = false;

    for ch in input.trim().chars() {
        let ch = ch.to_ascii_lowercase();

        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            if pending_dash && !normalized.is_empty() {
                normalized.push('-');
            }
            normalized.push(ch);
            pending_dash = false;
            continue;
        }

        if ch.is_ascii_whitespace() || ch == '_' || ch == '-' || ch == '.' {
            pending_dash = !normalized.is_empty();
        }
    }

    normalized
}

pub fn validate_username(input: &str) -> Result<String, ValidationError> {
    let normalized = normalize_username(input);
    if normalized.is_empty() {
        return Err(ValidationError::UsernameEmpty);
    }
    if normalized.len() > MAX_USERNAME_LENGTH {
        return Err(ValidationError::UsernameTooLong);
    }
    Ok(normalized)
}

/// Checks the name of an API token or session, returning it trimmed.
pub fn validate_login_name(input: &str) -> Result<String, ValidationError> {
    let name = input.trim();
    if name.is_empty()
        || name.chars().count() > MAX_LOGIN_NAME_LENGTH
        // Which could hide other entries when a terminal lists them
        || name.chars().any(char::is_control)
    {
        return Err(ValidationError::InvalidLoginName);
    }
    Ok(name.to_owned())
}

pub fn validate_title(title: &str) -> Result<(), ValidationError> {
    if title.trim().is_empty() {
        return Err(ValidationError::TitleEmpty);
    }
    check_text(title, MAX_TITLE_LENGTH, ValidationError::TitleTooLong)
}

pub fn validate_description(description: &str) -> Result<(), ValidationError> {
    check_text(
        description,
        MAX_DESCRIPTION_LENGTH,
        ValidationError::DescriptionTooLong,
    )
}

pub fn validate_message_body(body: &str) -> Result<(), ValidationError> {
    check_text(body, MAX_MESSAGE_LENGTH, ValidationError::MessageTooLong)
}

fn check_text(
    text: &str,
    max_length: usize,
    too_long: ValidationError,
) -> Result<(), ValidationError> {
    // Which PostgreSQL can't store
    if text.contains('\0') {
        return Err(ValidationError::NullCharacter);
    }
    if text.chars().count() > max_length {
        return Err(too_long);
    }
    Ok(())
}

/// Parses a host that a person entered, which may also have a URL scheme or
/// trailing slashes.
pub fn validate_host(input: &str) -> Result<Host, ValidationError> {
    let input = input.trim().to_ascii_lowercase();
    let host = input
        .strip_prefix("https://")
        .or_else(|| input.strip_prefix("http://"))
        .unwrap_or(&input);
    Host::parse(host.trim_end_matches('/'))
        .map_err(|_| ValidationError::InvalidHost)
}

/// When something expires, as people enter it, or `None` for never.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expiry(pub Option<OffsetDateTime>);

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
        .filter(|expires_at| *expires_at > OffsetDateTime::now_utc())
        .map(|expires_at| Self(Some(expires_at)))
        .ok_or("use days such as 7d, a future RFC 3339 time, or never")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_names_are_trimmed_and_printable() {
        assert_eq!(validate_login_name(" My bot ").unwrap(), "My bot");
        assert!(validate_login_name("  ").is_err());
        assert!(validate_login_name(&"é".repeat(100)).is_ok());
        assert!(validate_login_name(&"é".repeat(101)).is_err());
        assert!(validate_login_name("bot\x1b[1A\x1b[2K").is_err());
    }

    #[test]
    fn normalizes_usernames() {
        assert_eq!(normalize_username("John   Smith"), "john-smith");
        assert_eq!(normalize_username("John_Smith"), "john-smith");
        assert_eq!(normalize_username("John.Smith"), "john-smith");
        assert_eq!(normalize_username("__ John  Smith __"), "john-smith");
        assert_eq!(normalize_username("A@B!"), "ab");
    }

    #[test]
    fn rejects_empty_usernames() {
        assert_eq!(
            validate_username("___!!!").unwrap_err(),
            ValidationError::UsernameEmpty
        );
    }

    #[test]
    fn rejects_long_usernames() {
        assert_eq!(
            validate_username("abcdefghijklmnopqrstuvwxyz-123456").unwrap_err(),
            ValidationError::UsernameTooLong
        );
    }

    #[test]
    fn text_has_a_length_limit_and_no_null_characters() {
        for (validate, max_length) in [
            (validate_title as fn(&str) -> _, MAX_TITLE_LENGTH),
            (validate_description, MAX_DESCRIPTION_LENGTH),
            (validate_message_body, MAX_MESSAGE_LENGTH),
        ] {
            assert_eq!(validate(&"é".repeat(max_length)), Ok(()));
            assert!(validate(&"é".repeat(max_length + 1)).is_err());
            assert_eq!(validate("a\0b"), Err(ValidationError::NullCharacter));
        }
    }

    #[test]
    fn validates_entered_hosts() {
        for (input, host) in [
            (" HTTPS://Example.COM:7000/ ", "example.com"),
            ("http://localhost:7001//", "localhost:7001"),
            ("[::1]:7000", "[::1]"),
        ] {
            assert_eq!(validate_host(input).unwrap().as_str(), host, "{input}");
        }
        for input in
            ["example.com:abc", "example.com:7000:1", "exa$mple.com", ""]
        {
            assert!(validate_host(input).is_err(), "{input}");
        }
    }

    #[test]
    fn expiry_takes_days_times_and_never() {
        assert_eq!("never".parse(), Ok(Expiry(None)));
        let Expiry(time) = "9999-01-01T00:00:00Z".parse().unwrap();
        assert_eq!(time.unwrap().unix_timestamp(), 253_370_764_800);
        let Expiry(week) = "7d".parse().unwrap();
        let left = week.unwrap() - OffsetDateTime::now_utc();
        assert_eq!(left.whole_hours(), 7 * 24 - 1);
        for invalid in [
            "",
            "7",
            "0d",
            "-1d",
            "4294967295d",
            "tomorrow",
            "1970-01-01T00:00:00Z",
        ] {
            assert!(invalid.parse::<Expiry>().is_err(), "{invalid}");
        }
    }
}
