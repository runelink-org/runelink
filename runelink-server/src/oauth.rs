//! What apps need to log in as users with OAuth 2.1. An app sends its user to
//! the login page, and once they agree, gets a code to exchange for tokens.
//! Nothing is registered with the host: an app is identified by the URL of a
//! client ID metadata document that it publishes.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use runelink_client::validation::validate_login_name;
use runelink_types::{UserRef, app::AppAuthorizationRequest};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;

use crate::{
    bearer_auth::ClientAuth,
    error::{ApiError, ApiResult},
    state::AppState,
};

/// How long an app has to exchange a code.
const CODE_LIFETIME: Duration = Duration::from_secs(5 * 60);

/// Client IDs are stored and indexed.
const MAX_CLIENT_ID_LENGTH: usize = 500;

/// The parts of a client ID metadata document that the host uses.
#[derive(Deserialize)]
struct ClientMetadata {
    client_id: String,
    client_name: String,
    redirect_uris: Vec<String>,
}

/// A request to be connected from an app that is who it says it is, and that
/// the user can be sent back to.
pub struct CheckedRequest {
    pub request: AppAuthorizationRequest,
    pub app_name: String,
    /// Why the user can't agree to it, if they can't.
    pub problem: Option<RequestProblem>,
}

/// What is wrong with an app's request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RequestProblem {
    /// The OAuth error code that tells the app.
    pub code: &'static str,
    pub reason: &'static str,
}

impl CheckedRequest {
    /// Where to send the user back to, with the outcome.
    pub fn redirect_url(&self, issuer: &str, outcome: (&str, &str)) -> String {
        let mut url = Url::parse(&self.request.redirect_uri)
            .expect("the redirect URI was parsed when it was checked");
        let mut query = url.query_pairs_mut();
        query.append_pair(outcome.0, outcome.1);
        if let Some(state) = &self.request.state {
            query.append_pair("state", state);
        }
        query.append_pair("iss", issuer);
        drop(query);
        url.into()
    }
}

pub async fn check_request(
    state: &AppState,
    request: AppAuthorizationRequest,
) -> ApiResult<CheckedRequest> {
    let invalid = |reason: &str| ApiError::BadRequest(reason.into());
    let metadata = fetch_metadata(state, &request.client_id).await?;
    if !metadata
        .redirect_uris
        .iter()
        .any(|registered| redirect_matches(registered, &request.redirect_uri))
    {
        return Err(invalid("The app doesn't list this redirect URI"));
    }
    let app_name = validate_login_name(&metadata.client_name)
        .map_err(|error| ApiError::invalid_field("client_name", error))?;
    Ok(CheckedRequest {
        problem: find_problem(&state.config.public_url, &request),
        request,
        app_name,
    })
}

fn find_problem(
    public_url: &str,
    request: &AppAuthorizationRequest,
) -> Option<RequestProblem> {
    let problem = |code, reason| Some(RequestProblem { code, reason });
    if request.response_type.as_deref() != Some("code") {
        return problem(
            "unsupported_response_type",
            "The app must ask for a code",
        );
    }
    if let Some(resource) = &request.resource
        && !is_own_resource(public_url, resource)
    {
        return problem(
            "invalid_target",
            "The app asks for access to another host",
        );
    }
    let is_hash = |challenge: &String| {
        URL_SAFE_NO_PAD
            .decode(challenge)
            .is_ok_and(|hash| hash.len() == Sha256::output_size())
    };
    if request.code_challenge_method.as_deref() != Some("S256")
        || !request.code_challenge.as_ref().is_some_and(is_hash)
    {
        return problem("invalid_request", "The app must use PKCE with S256");
    }
    None
}

async fn fetch_metadata(
    state: &AppState,
    client_id: &str,
) -> ApiResult<ClientMetadata> {
    let invalid = |reason: &str| ApiError::BadRequest(reason.into());
    let url = metadata_url(client_id, state.config.secure)
        .ok_or_else(|| invalid("The app's client ID isn't a metadata URL"))?;
    let metadata: ClientMetadata =
        state.fetch_json(url).await.map_err(|reason| {
            log::warn!("Failed fetching app metadata {client_id}: {reason}");
            invalid("Couldn't load the app's metadata")
        })?;
    if metadata.client_id != client_id {
        return Err(invalid("The app's metadata is for another client ID"));
    }
    Ok(metadata)
}

/// Parses a client ID, if it is a URL that a metadata document can be at.
/// Hosts that aren't secure themselves, as in local development, also allow
/// plain HTTP.
fn metadata_url(client_id: &str, secure: bool) -> Option<Url> {
    let url = Url::parse(client_id).ok()?;
    let is_valid = client_id.len() <= MAX_CLIENT_ID_LENGTH
        && (url.scheme() == "https" || !secure && url.scheme() == "http")
        && url.path() != "/"
        && url.username().is_empty()
        && url.password().is_none()
        && url.fragment().is_none()
        // Which also rules out dot segments
        && url.as_str() == client_id;
    is_valid.then_some(url)
}

/// Whether an app may have its user sent to `requested`, given a redirect URI
/// in its metadata. Apps on the user's own device choose a port each time.
fn redirect_matches(registered: &str, requested: &str) -> bool {
    let Ok(mut url) = Url::parse(requested) else {
        return false;
    };
    let is_loopback = url.scheme() == "http"
        && matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if url.fragment().is_some() || !(url.scheme() == "https" || is_loopback) {
        return false;
    }
    if !is_loopback {
        return registered == requested;
    }
    Url::parse(registered).is_ok_and(|mut registered| {
        url.set_port(None).is_ok()
            && registered.set_port(None).is_ok()
            && url == registered
    })
}

/// Whether a resource that an app asks for is on this host.
fn is_own_resource(public_url: &str, resource: &str) -> bool {
    Url::parse(resource).is_ok_and(|resource| {
        resource.origin().ascii_serialization() == public_url
    })
}

/// A user's agreement to let an app log in as `user_ref`.
#[derive(Clone)]
pub struct Approval {
    /// Who agreed, and how they were logged in, which must still be so when
    /// the app logs in.
    pub approved_by: ClientAuth,
    pub user_ref: UserRef,
    pub app_name: String,
    pub request: AppAuthorizationRequest,
}

/// The codes that apps haven't exchanged yet. They are only kept in memory, so
/// a restart makes the few users who are connecting an app start over.
#[derive(Clone, Default)]
pub struct AuthorizationCodes(Arc<Mutex<HashMap<String, (Approval, Instant)>>>);

impl std::fmt::Debug for AuthorizationCodes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AuthorizationCodes([REDACTED])")
    }
}

impl AuthorizationCodes {
    pub fn insert(&self, code: String, approval: Approval) {
        let now = Instant::now();
        let mut codes = self.0.lock().expect("the lock is never poisoned");
        codes.retain(|_, (_, expires_at)| *expires_at > now);
        codes.insert(code, (approval, now + CODE_LIFETIME));
    }

    /// Takes the approval that a code was issued for, if the app proves that it
    /// asked for it. A code only works once, even if this fails.
    pub fn exchange(
        &self,
        code: &str,
        client_id: &str,
        redirect_uri: Option<&str>,
        code_verifier: &str,
    ) -> Option<Approval> {
        let (approval, expires_at) = self
            .0
            .lock()
            .expect("the lock is never poisoned")
            .remove(code)?;
        let challenge = URL_SAFE_NO_PAD.encode(Sha256::digest(code_verifier));
        let request = &approval.request;
        let is_valid = expires_at > Instant::now()
            && request.client_id == client_id
            && redirect_uri.is_none_or(|uri| request.redirect_uri == uri)
            && request.code_challenge == Some(challenge);
        is_valid.then_some(approval)
    }
}

#[cfg(test)]
mod tests {
    use runelink_types::Host;

    use super::*;

    /// With the code challenge that RFC 7636 has as an example.
    fn request() -> AppAuthorizationRequest {
        AppAuthorizationRequest {
            client_id: "https://app.com/client".into(),
            redirect_uri: "https://app.com/cb".into(),
            response_type: Some("code".into()),
            code_challenge: Some(
                "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM".into(),
            ),
            code_challenge_method: Some("S256".into()),
            state: None,
            resource: Some("https://runelink.chat/mcp".into()),
        }
    }

    #[test]
    fn client_ids_are_metadata_urls() {
        for (client_id, is_valid) in [
            ("https://claude.ai/oauth/metadata", true),
            ("https://example.com:8443/app.json", true),
            ("https://example.com", false),
            ("https://example.com/", false),
            ("https://example.com/a/../b", false),
            ("https://example.com/app#a", false),
            ("https://user@example.com/app", false),
            ("http://example.com/app", false),
            ("Runelink CLI", false),
        ] {
            let url = metadata_url(client_id, true);
            assert_eq!(url.is_some(), is_valid, "{client_id}");
        }
        assert!(metadata_url("http://localhost:8080/app", false).is_some());
        let long = format!("https://example.com/{}", "a".repeat(500));
        assert!(metadata_url(&long, true).is_none());
    }

    #[test]
    fn redirects_only_go_where_the_app_lists() {
        for (registered, requested, matches) in [
            ("https://app.com/cb", "https://app.com/cb", true),
            ("https://app.com/cb", "https://app.com/cb?a=b", false),
            ("https://app.com/cb", "https://app.com:8443/cb", false),
            ("https://app.com/cb", "https://evil.com/cb", false),
            ("http://localhost/cb", "http://localhost:5123/cb", true),
            ("http://localhost:1/cb", "http://localhost:5123/cb", true),
            ("http://localhost/cb", "http://localhost:5123/other", false),
            ("http://localhost/cb", "http://127.0.0.1:5123/cb", false),
            ("http://localhost/cb", "http://localhost@evil.com/cb", false),
            ("http://app.com/cb", "http://app.com/cb", false),
            ("javascript:alert(1)", "javascript:alert(1)", false),
            ("https://app.com/cb#a", "https://app.com/cb#a", false),
        ] {
            assert_eq!(
                redirect_matches(registered, requested),
                matches,
                "{registered} {requested}"
            );
        }
    }

    #[test]
    fn resources_are_on_this_host() {
        for (resource, is_own) in [
            ("https://runelink.chat", true),
            ("https://runelink.chat/mcp", true),
            ("https://runelink.chat:443/mcp", true),
            ("https://runelink.chat:7000/mcp", false),
            ("https://runelink.chat.evil.com/mcp", false),
        ] {
            let matches = is_own_resource("https://runelink.chat", resource);
            assert_eq!(matches, is_own, "{resource}");
        }
    }

    #[test]
    fn requests_must_use_pkce_for_this_host() {
        type Change = fn(&mut AppAuthorizationRequest);
        let cases: [(Change, Option<&str>); 7] = [
            (|_| {}, None),
            (|request| request.resource = None, None),
            (
                |request| request.response_type = None,
                Some("unsupported_response_type"),
            ),
            (
                |request| request.resource = Some("https://b.com/mcp".into()),
                Some("invalid_target"),
            ),
            (
                |request| request.code_challenge = None,
                Some("invalid_request"),
            ),
            (
                |request| request.code_challenge = Some("short".into()),
                Some("invalid_request"),
            ),
            (
                |request| request.code_challenge_method = Some("plain".into()),
                Some("invalid_request"),
            ),
        ];
        for (change, code) in cases {
            let mut request = request();
            change(&mut request);
            let problem = find_problem("https://runelink.chat", &request);
            assert_eq!(problem.map(|problem| problem.code), code);
        }
    }

    #[test]
    fn codes_work_once_for_the_app_that_asked() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        let user_ref =
            UserRef::new("alice".into(), Host::parse("localhost").unwrap());
        let approval = Approval {
            approved_by: ClientAuth::for_test(user_ref.clone()),
            user_ref,
            app_name: "App".into(),
            request: request(),
        };
        let codes = AuthorizationCodes::default();
        let exchange = |client_id, redirect_uri, verifier| {
            codes.insert("code".into(), approval.clone());
            let exchanged =
                codes.exchange("code", client_id, redirect_uri, verifier);
            // Whether or not it worked, the code is used up.
            assert!(
                codes
                    .exchange("code", client_id, redirect_uri, verifier)
                    .is_none()
            );
            exchanged.is_some()
        };
        let client_id = "https://app.com/client";
        assert!(exchange(client_id, None, verifier));
        assert!(exchange(client_id, Some("https://app.com/cb"), verifier));
        assert!(!exchange(client_id, Some("https://evil.com/cb"), verifier));
        assert!(!exchange("https://evil.com/client", None, verifier));
        assert!(!exchange(client_id, None, "wrong"));
    }
}
