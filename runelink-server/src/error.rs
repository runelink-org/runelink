use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use runelink_client::Error as ClientError;
use runelink_types::{
    message::{DuplicateMessage, MessageRef},
    ws::WsError,
};
use serde::Serialize;
use thiserror::Error;
use tokio::task::JoinError;

pub type ApiResult<T> = std::result::Result<T, ApiError>;

#[derive(Error, Debug)]
pub enum ApiError {
    #[error("Database connection error: {0}")]
    DbConnectionError(String),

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

    #[error("Unauthorized: {0}")]
    AuthError(String),

    #[error("Bad request: {0}")]
    BadRequest(String),

    #[error("Unknown error: {0}")]
    Unknown(String),

    #[error("Internal error: {0}")]
    Internal(String),

    #[error("Upstream error: {0}")]
    Client(#[from] ClientError),
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        match e {
            sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => {
                ApiError::DbConnectionError(e.to_string())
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
    /// Details for clients, the same over HTTP and WebSockets.
    fn duplicate_details(&self) -> Option<DuplicateMessage> {
        match self {
            ApiError::DuplicateMessage(message_ref) => Some(DuplicateMessage {
                message_ref: message_ref.clone(),
            }),
            _ => None,
        }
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
    /// Only for errors that clients handle by code, like their WebSocket
    /// replies, with the same details.
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    details: Option<DuplicateMessage>,
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let status = match self {
            ApiError::DbConnectionError(_)
            | ApiError::DatabaseError(_)
            | ApiError::Internal(_)
            | ApiError::Unknown(_) => StatusCode::INTERNAL_SERVER_ERROR,
            ApiError::Conflict(_)
            | ApiError::DuplicateMessage(_)
            | ApiError::UniqueViolation
            | ApiError::ForeignKeyViolation => StatusCode::CONFLICT,
            ApiError::NotFound => StatusCode::NOT_FOUND,
            ApiError::AuthError(_) => StatusCode::UNAUTHORIZED,
            ApiError::BadRequest(_) => StatusCode::BAD_REQUEST,
            ApiError::Client(ref client_err) => match client_err {
                ClientError::Status(code, _) => *code,
                _ => StatusCode::BAD_GATEWAY,
            },
        };
        let details = self.duplicate_details();
        let body = Json(ErrorResponse {
            error: self.to_string(),
            code: details.is_some().then_some(DuplicateMessage::CODE),
            details,
        });
        (status, body).into_response()
    }
}

impl From<ApiError> for WsError {
    fn from(error: ApiError) -> Self {
        let code = match error {
            ApiError::AuthError(_) => "auth_error",
            ApiError::BadRequest(_) => "bad_request",
            ApiError::NotFound => "not_found",
            ApiError::Conflict(_)
            | ApiError::UniqueViolation
            | ApiError::ForeignKeyViolation => "conflict",
            ApiError::DuplicateMessage(_) => DuplicateMessage::CODE,
            ApiError::DbConnectionError(_)
            | ApiError::DatabaseError(_)
            | ApiError::Internal(_)
            | ApiError::Unknown(_)
            | ApiError::Client(_) => "internal_error",
        };
        let details = error
            .duplicate_details()
            .and_then(|details| serde_json::to_value(details).ok());
        // The code already names the kind of error, which a peer adds back
        // when it passes the error on.
        let message = match error {
            ApiError::AuthError(message)
            | ApiError::BadRequest(message)
            | ApiError::Conflict(message) => message,
            error => error.to_string(),
        };
        WsError {
            code: code.to_string(),
            message,
            details,
        }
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

    #[test]
    fn errors_passed_between_hosts_keep_their_message_and_details() {
        let host = Host::parse("peer.example").unwrap();
        for error in [
            ApiError::AuthError("x".into()),
            ApiError::BadRequest("x".into()),
            ApiError::Conflict("x".into()),
            ApiError::DuplicateMessage(MessageRef::new(
                host.clone(),
                MessageId::new(),
            )),
        ] {
            let sent = WsError::from(error);
            let received = FederationRequestError::Remote {
                code: sent.code.clone(),
                message: sent.message.clone(),
                error: Box::new(sent.clone()),
            }
            .into_api_error(&host);
            assert_eq!(WsError::from(received), sent);
        }
    }

    #[test]
    fn peers_only_name_their_own_messages_as_duplicates() {
        let peer = Host::parse("peer.example").unwrap();
        let other = Host::parse("other.example").unwrap();
        let sent = WsError::from(ApiError::DuplicateMessage(MessageRef::new(
            other,
            MessageId::new(),
        )));
        let received = FederationRequestError::Remote {
            code: sent.code.clone(),
            message: sent.message.clone(),
            error: Box::new(sent),
        }
        .into_api_error(&peer);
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
