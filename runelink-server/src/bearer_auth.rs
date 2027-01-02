use crate::{
    auth_service,
    error::{ApiError, ApiResult},
    jwks_resolver,
    state::AppState,
};
use axum::http::HeaderMap;
use axum::http::header;
use runelink_client::validation::{MAX_USERNAME_LENGTH, ValidationError};
use runelink_types::{Host, LoginId, LoginSessionId, UserRef};

pub fn extract_bearer_token(headers: &HeaderMap) -> ApiResult<String> {
    let auth_header = headers
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .ok_or_else(|| {
            ApiError::Unauthenticated("Missing Authorization header".into())
        })?;
    let token = auth_header
        .split_once(' ')
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
        .ok_or_else(|| {
            ApiError::Unauthenticated(
                "Invalid Authorization header format".into(),
            )
        })?
        .1
        .trim();
    Ok(token.into())
}

/// What a client authenticated with, which must still exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Credential {
    ApiToken(LoginId),
    Session(LoginSessionId),
}

/// A user of this host, and how they are logged in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClientAuth {
    pub user_ref: UserRef,
    pub credential: Credential,
}

impl ClientAuth {
    pub async fn from_headers(
        headers: &HeaderMap,
        state: &AppState,
    ) -> ApiResult<Self> {
        let token = extract_bearer_token(headers)?;
        auth_service::authenticate_access_token(state, &token).await
    }

    #[cfg(test)]
    pub fn for_test(user_ref: UserRef) -> Self {
        Self {
            user_ref,
            credential: Credential::Session(LoginSessionId::new()),
        }
    }
}

/// A peer host, and the user it acts for, if any.
#[derive(Clone, Debug)]
pub struct FederationAuth {
    host: Host,
    user_ref: Option<UserRef>,
}

impl FederationAuth {
    /// A peer may only act for users whose home host is that peer, with names
    /// no longer than hosts give their users.
    pub fn new(host: Host, user_ref: Option<UserRef>) -> ApiResult<Self> {
        if let Some(user_ref) = &user_ref
            && user_ref.host != host
        {
            return Err(ApiError::Forbidden(format!(
                "Federation delegation mismatch: {host} cannot act for {user_ref}"
            )));
        }
        if let Some(user_ref) = &user_ref
            && user_ref.name.len() > MAX_USERNAME_LENGTH
        {
            return Err(ApiError::BadRequest(
                ValidationError::UsernameTooLong.to_string(),
            ));
        }
        Ok(Self { host, user_ref })
    }

    pub async fn from_headers(
        headers: &HeaderMap,
        state: &AppState,
    ) -> ApiResult<Self> {
        let token = extract_bearer_token(headers)?;
        let expected_audience = state.config.api_url();
        let host = jwks_resolver::decode_federation_jwt(
            state,
            &token,
            &expected_audience,
        )
        .await?;
        // Tokens name only the peer, so it acts for no user yet.
        Ok(Self {
            host,
            user_ref: None,
        })
    }

    pub fn host(&self) -> &Host {
        &self.host
    }

    pub fn user_ref(&self) -> Option<&UserRef> {
        self.user_ref.as_ref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_headers(auth_value: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(value) = auth_value {
            headers.insert(header::AUTHORIZATION, value.parse().unwrap());
        }
        headers
    }

    #[test]
    fn test_valid_bearer_token() {
        let headers = make_headers(Some("Bearer abc.def.ghi"));
        let token = extract_bearer_token(&headers).expect("token should parse");
        assert_eq!(token, "abc.def.ghi");
        let headers = make_headers(Some("bearer abc.def.ghi"));
        assert_eq!(extract_bearer_token(&headers).unwrap(), "abc.def.ghi");
    }

    #[test]
    fn test_missing_header() {
        let headers = make_headers(None);
        let err = extract_bearer_token(&headers).unwrap_err();
        match err {
            ApiError::Unauthenticated(msg) => {
                assert!(msg.contains("Missing Authorization"))
            }
            _ => panic!("unexpected error type"),
        }
    }

    #[test]
    fn test_wrong_prefix() {
        // Missing "Bearer " prefix
        let headers = make_headers(Some("Token abc.def.ghi"));
        let err = extract_bearer_token(&headers).unwrap_err();
        match err {
            ApiError::Unauthenticated(msg) => {
                assert!(msg.contains("Invalid Authorization"))
            }
            _ => panic!("unexpected error type"),
        }
    }

    #[test]
    fn test_empty_bearer_token() {
        let headers = make_headers(Some("Bearer "));
        let token =
            extract_bearer_token(&headers).expect("should parse but be empty");
        assert_eq!(token, "");
    }

    #[test]
    fn test_federation_delegation_requires_home_host() {
        let peer = Host::parse("peer.example").unwrap();
        let other = Host::parse("other.example").unwrap();
        let own_user = UserRef::new("alice".into(), peer.clone());
        let other_user = UserRef::new("bob".into(), other);
        assert!(FederationAuth::new(peer.clone(), None).is_ok());
        assert!(FederationAuth::new(peer.clone(), Some(own_user)).is_ok());
        let long_name = UserRef::new("x".repeat(33), peer.clone());
        assert!(FederationAuth::new(peer.clone(), Some(long_name)).is_err());
        assert!(FederationAuth::new(peer, Some(other_user)).is_err());
    }

    #[test]
    fn test_non_utf8_header() {
        use axum::http::HeaderValue;
        let mut headers = HeaderMap::new();
        // Invalid UTF-8 sequence
        let value = HeaderValue::from_bytes(b"Bearer \xFF\xFE").unwrap();
        headers.insert(header::AUTHORIZATION, value);
        let err = extract_bearer_token(&headers).unwrap_err();
        match err {
            ApiError::Unauthenticated(msg) => {
                assert!(msg.contains("Missing Authorization"));
            }
            _ => panic!("unexpected error type"),
        }
    }
}
