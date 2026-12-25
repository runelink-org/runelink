use serde::{Deserialize, Serialize};

/// What an app asks for when it sends a user to connect it, as in the query
/// of its OAuth authorization request.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppAuthorizationRequest {
    /// The URL of the app's client ID metadata document
    pub client_id: String,
    pub redirect_uri: String,
    pub response_type: Option<String>,
    pub code_challenge: Option<String>,
    pub code_challenge_method: Option<String>,
    pub state: Option<String>,
    pub resource: Option<String>,
}

/// An app that asks to be connected, for the user to decide.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppAuthorizationPreview {
    /// Chosen by the app. Only its client ID says who it is.
    pub app_name: String,
    /// Why the user can't agree, if the app's request is invalid
    pub problem: Option<String>,
    /// Where to send the user if they refuse or can't agree
    pub deny_url: String,
}

/// Lets an app log in as the user, or as one of their linked accounts.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct NewAppAuthorization {
    pub request: AppAuthorizationRequest,
    pub linked_account_name: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppAuthorization {
    /// Where to send the user, with a code that the app logs in with
    pub redirect_url: String,
}

impl std::fmt::Debug for AppAuthorization {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AppAuthorization")
            .field("redirect_url", &"[REDACTED]")
            .finish()
    }
}
