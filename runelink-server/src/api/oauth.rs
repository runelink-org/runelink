//! The endpoints that apps use, which are standard OAuth rather than part of
//! Runelink's own API, so they need no capability header.

use axum::{
    Form, Json,
    extract::{RawQuery, State},
    http::{StatusCode, header},
    response::{IntoResponse, Redirect, Response},
};
use log::debug;
use runelink_types::auth::AuthTokenRefreshRequest;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{auth_service, error::ApiError, state::AppState};

/// GET /.well-known/oauth-authorization-server
pub async fn metadata(State(state): State<AppState>) -> Json<Value> {
    debug!("GET /.well-known/oauth-authorization-server");
    let issuer = &state.config.public_url;
    Json(json!({
        "issuer": issuer,
        "authorization_endpoint": format!("{issuer}/oauth/authorize"),
        "token_endpoint": format!("{issuer}/oauth/token"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "client_id_metadata_document_supported": true,
        "authorization_response_iss_parameter_supported": true,
    }))
}

/// GET /oauth/authorize, which sends the user to the login page
pub async fn authorize(
    State(state): State<AppState>,
    RawQuery(query): RawQuery,
) -> Redirect {
    debug!("GET /oauth/authorize");
    let mut url = state.config.login_page.clone();
    // This host comes first, so that the app can't name another one.
    let query = format!(
        "host={}&{}",
        state.config.public_host(),
        query.unwrap_or_default()
    );
    url.set_query(Some(&query));
    Redirect::to(url.as_str())
}

#[derive(Deserialize)]
#[serde(tag = "grant_type", rename_all = "snake_case")]
pub enum TokenRequest {
    AuthorizationCode {
        code: String,
        client_id: String,
        code_verifier: String,
        redirect_uri: Option<String>,
    },
    RefreshToken {
        refresh_token: String,
        client_id: String,
    },
    #[serde(other)]
    Unsupported,
}

pub enum TokenError {
    UnsupportedGrantType,
    InvalidRequest(String),
    InvalidGrant,
    Server(ApiError),
}

impl IntoResponse for TokenError {
    fn into_response(self) -> Response {
        let (error, description) = match self {
            Self::UnsupportedGrantType => (
                "unsupported_grant_type",
                "Expected authorization_code or refresh_token".into(),
            ),
            Self::InvalidRequest(reason) => ("invalid_request", reason),
            Self::InvalidGrant => (
                "invalid_grant",
                "The code or refresh token is expired, revoked, or not for \
                 this app"
                    .into(),
            ),
            Self::Server(error) => return error.into_response(),
        };
        let body = json!({ "error": error, "error_description": description });
        (StatusCode::BAD_REQUEST, Json(body)).into_response()
    }
}

impl From<ApiError> for TokenError {
    fn from(error: ApiError) -> Self {
        match error {
            // The user may have been deleted
            ApiError::Unauthenticated(_) | ApiError::ForeignKeyViolation => {
                Self::InvalidGrant
            }
            error => Self::Server(error),
        }
    }
}

/// POST /oauth/token
pub async fn token(
    State(state): State<AppState>,
    request: Result<
        Form<TokenRequest>,
        axum::extract::rejection::FormRejection,
    >,
) -> Result<impl IntoResponse, TokenError> {
    debug!("POST /oauth/token");
    let Form(request) = request
        .map_err(|error| TokenError::InvalidRequest(error.body_text()))?;
    let issued = match request {
        TokenRequest::AuthorizationCode {
            code,
            client_id,
            code_verifier,
            redirect_uri,
        } => {
            let approval = state
                .authorization_codes
                .exchange(
                    &code,
                    &client_id,
                    redirect_uri.as_deref(),
                    &code_verifier,
                )
                .ok_or(TokenError::InvalidGrant)?;
            auth_service::issue_app_token(&state, approval).await?
        }
        TokenRequest::RefreshToken {
            refresh_token,
            client_id,
        } => {
            auth_service::issue_refresh_token(
                &state,
                AuthTokenRefreshRequest {
                    refresh_token,
                    scope: None,
                    client_id: Some(client_id),
                },
            )
            .await?
        }
        TokenRequest::Unsupported => {
            return Err(TokenError::UnsupportedGrantType);
        }
    };
    Ok(([(header::CACHE_CONTROL, "no-store")], Json(issued.response)))
}
