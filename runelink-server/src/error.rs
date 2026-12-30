use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use runelink_types::{
    Host,
    message::{DuplicateMessage, MessageRef},
    ws::{UnreachablePeer, WsError},
};
use serde::Serialize;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::task::JoinError;

pub type ApiResult<T> = std::result::Result<T, ApiError>;

#[derive(Error, Debug)]
pub enum ApiError {
    #[error("Unique constraint violation")]
    UniqueViolation,

    #[error("A referenced resource no longer exists")]
    ForeignKeyViolation,

    #[error("Conflict: {0}")]
    Conflict(String),

    /// The author already sent a message with the new message's idempotency
    /// key.
    #[error("Message {0} was already sent with this idempotency key")]
    DuplicateMessage(MessageRef),

    #[error("Resource not found")]
    NotFound,

    #[error("Database error: {0}")]
    DatabaseError(String),

    /// The request needs a login, or its credentials don't work. Clients log
    /// in again when they get this, so it is never for a failed permission
    /// check, nor for what a peer says of this host.
    #[error("Unauthenticated: {0}")]
    Unauthenticated(String),

    #[error("Forbidden: {0}")]
    Forbidden(String),

    #[error("Bad request: {0}")]
    BadRequest(String),

    /// A field of the request is invalid, by its name in the protocol.
    #[error("Bad request: {message}")]
    InvalidField { field: String, message: String },

    /// A peer host can't be reached or doesn't answer. The message says which.
    #[error("{message}")]
    PeerUnreachable { host: Host, message: String },

    /// The host can't do this right now, but may if asked again.
    #[error("Unavailable: {0}")]
    Unavailable(String),

    #[error("Unknown error: {0}")]
    Unknown(String),

    #[error("Internal error: {0}")]
    Internal(String),
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        match e {
            sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => {
                ApiError::Unavailable(e.to_string())
            }

            sqlx::Error::Database(db_err) => match db_err.code().as_deref() {
                Some("23505") => ApiError::UniqueViolation,
                // A concurrent change removed a referenced row
                Some("23503" | "23001") => {
                    log::warn!("Foreign key violation: {}", db_err.message());
                    ApiError::ForeignKeyViolation
                }
                _ => ApiError::DatabaseError(db_err.message().to_string()),
            },

            sqlx::Error::RowNotFound => ApiError::NotFound,

            _ => ApiError::Unknown(e.to_string()),
        }
    }
}

impl ApiError {
    pub fn invalid_field(field: &str, error: impl ToString) -> Self {
        Self::InvalidField {
            field: field.into(),
            message: error.to_string(),
        }
    }

    /// The HTTP status, and the error for clients and peers, which is the same
    /// over HTTP and WebSockets.
    fn into_reply(self) -> (StatusCode, WsError) {
        let log_message = self.to_string();
        let (status, code, message, details) = match self {
            Self::Unauthenticated(message) => {
                (StatusCode::UNAUTHORIZED, "unauthenticated", message, None)
            }
            Self::Forbidden(message) => {
                (StatusCode::FORBIDDEN, "forbidden", message, None)
            }
            Self::BadRequest(message) => {
                (StatusCode::BAD_REQUEST, "bad_request", message, None)
            }
            Self::InvalidField { field, message } => (
                StatusCode::BAD_REQUEST,
                "bad_request",
                message,
                Some(json!({ "field": field })),
            ),
            // The same whether it is missing or the user may not know of it
            Self::NotFound => (
                StatusCode::NOT_FOUND,
                "not_found",
                "This doesn't exist, or you don't have access to it".into(),
                None,
            ),
            Self::Conflict(message) => {
                (StatusCode::CONFLICT, "conflict", message, None)
            }
            Self::UniqueViolation => (
                StatusCode::CONFLICT,
                "conflict",
                "This already exists".into(),
                None,
            ),
            Self::ForeignKeyViolation => (
                StatusCode::CONFLICT,
                "conflict",
                "Something this needs no longer exists".into(),
                None,
            ),
            Self::DuplicateMessage(message_ref) => (
                StatusCode::CONFLICT,
                DuplicateMessage::CODE,
                log_message,
                Some(json!(DuplicateMessage { message_ref })),
            ),
            Self::PeerUnreachable { host, message } => (
                StatusCode::BAD_GATEWAY,
                UnreachablePeer::CODE,
                message,
                Some(json!(UnreachablePeer { host })),
            ),
            Self::Unavailable(_) => {
                log::warn!("A request failed for now: {log_message}");
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "The host can't do this right now. Try again.".into(),
                    None,
                )
            }
            // The cause may hold what isn't for others, so it is only logged
            Self::DatabaseError(_) | Self::Internal(_) | Self::Unknown(_) => {
                log::error!("A request failed: {log_message}");
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "Something went wrong on the host".into(),
                    None,
                )
            }
        };
        let error = WsError {
            code: code.into(),
            message,
            details,
        };
        (status, error)
    }
}

impl From<JoinError> for ApiError {
    fn from(e: JoinError) -> Self {
        ApiError::Unknown(format!("Join error: {e}"))
    }
}

#[derive(Serialize)]
struct ErrorResponse {
    error: String,
    code: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<Value>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, error) = self.into_reply();
        let body = Json(ErrorResponse {
            error: error.message,
            code: error.code,
            details: error.details,
        });
        (status, body).into_response()
    }
}

impl From<ApiError> for WsError {
    fn from(error: ApiError) -> Self {
        error.into_reply().1
    }
}

#[cfg(test)]
mod tests {
    use axum::{http::StatusCode, response::IntoResponse};
    use runelink_types::{
        Host,
        message::{DuplicateMessage, MessageId, MessageRef},
        ws::WsError,
    };

    use super::ApiError;
    use crate::ws::error::FederationRequestError;

    fn pass_on(sent: WsError, peer: &Host) -> ApiError {
        FederationRequestError::Remote(Box::new(sent)).into_api_error(peer)
    }

    #[test]
    fn errors_passed_between_hosts_stay_the_same() {
        let host = Host::parse("peer.example").unwrap();
        for error in [
            ApiError::Forbidden("x".into()),
            ApiError::BadRequest("x".into()),
            ApiError::InvalidField {
                field: "title".into(),
                message: "x".into(),
            },
            ApiError::NotFound,
            ApiError::Conflict("x".into()),
            ApiError::DuplicateMessage(MessageRef::new(
                host.clone(),
                MessageId::new(),
            )),
            ApiError::PeerUnreachable {
                host: Host::parse("other.example").unwrap(),
                message: "x".into(),
            },
            ApiError::Unavailable("x".into()),
        ] {
            let sent = WsError::from(error);
            let received = pass_on(sent.clone(), &host);
            assert_eq!(WsError::from(received), sent);
        }
    }

    /// Clients would drop their logins.
    #[test]
    fn peers_cannot_say_that_a_user_is_logged_out() {
        let host = Host::parse("peer.example").unwrap();
        let sent = WsError::from(ApiError::Unauthenticated("x".into()));
        let received = WsError::from(pass_on(sent, &host));
        assert_eq!(received.code, "internal_error");
    }

    #[test]
    fn causes_of_internal_errors_are_not_sent() {
        let sent = WsError::from(ApiError::DatabaseError("secret".into()));
        assert!(!sent.message.contains("secret"));
    }

    #[test]
    fn peers_only_name_their_own_messages_as_duplicates() {
        let peer = Host::parse("peer.example").unwrap();
        let other = Host::parse("other.example").unwrap();
        let sent = WsError::from(ApiError::DuplicateMessage(MessageRef::new(
            other,
            MessageId::new(),
        )));
        let received = pass_on(sent, &peer);
        assert!(matches!(received, ApiError::Internal(_)), "{received:?}");
    }

    #[tokio::test]
    async fn http_duplicate_message_errors_carry_the_original_message() {
        let message_ref = MessageRef::new(
            Host::parse("peer.example").unwrap(),
            MessageId::new(),
        );
        let response =
            ApiError::DuplicateMessage(message_ref.clone()).into_response();
        assert_eq!(response.status(), StatusCode::CONFLICT);
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(body["code"], DuplicateMessage::CODE);
        assert_eq!(
            body["details"],
            serde_json::to_value(DuplicateMessage { message_ref }).unwrap()
        );
    }
}
