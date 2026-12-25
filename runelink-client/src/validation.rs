use runelink_types::host::Host;
use std::{error::Error, fmt};

pub const MAX_USERNAME_LENGTH: usize = 32;
pub const MAX_LOGIN_NAME_LENGTH: usize = 100;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationError {
    UsernameEmpty,
    UsernameTooLong,
    InvalidLoginName,
    InvalidHost,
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
}
