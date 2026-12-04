use runelink_types::{
    host::Host, ids::RequestId, message::DuplicateMessage, ws::WsError,
};
use thiserror::Error;

use crate::error::ApiError;

pub type FederationRequestResult<T> = Result<T, FederationRequestError>;

#[derive(Debug, Error)]
pub enum FederationRequestError {
    #[error("No active federation connection for host '{host}'")]
    HostUnavailable { host: Host },
    #[error("{host} does not support the {capability} capability")]
    UnsupportedCapability { host: Host, capability: String },
    #[error("Timed out waiting for request '{request_id}' reply from '{host}'")]
    Timeout { host: Host, request_id: RequestId },
    #[error("Request '{request_id}' waiter dropped before completion")]
    ChannelClosed { request_id: RequestId },
    #[error("Remote federation error [{code}]: {message}")]
    Remote {
        code: String,
        message: String,
        error: Box<WsError>,
    },
}

impl FederationRequestError {
    pub fn into_api_error(self, host: &Host) -> ApiError {
        match self {
            FederationRequestError::HostUnavailable { .. } => {
                ApiError::Internal(format!(
                    "No active federation websocket connection for host {host}"
                ))
            }
            FederationRequestError::UnsupportedCapability {
                capability,
                ..
            } => ApiError::BadRequest(format!(
                "{host} does not support the {capability} capability"
            )),
            FederationRequestError::Timeout { .. } => {
                ApiError::Internal(format!(
                    "Timed out waiting for federation websocket reply from {host}"
                ))
            }
            FederationRequestError::ChannelClosed { .. } => {
                ApiError::Internal(format!(
                    "Federation websocket reply channel closed for host {host}"
                ))
            }
            FederationRequestError::Remote {
                code,
                message,
                error,
            } => {
                // The original message is on the peer, like the channel.
                if code == DuplicateMessage::CODE
                    && let Some(details) = error.details
                    && let Ok(duplicate) =
                        serde_json::from_value::<DuplicateMessage>(details)
                    && duplicate.message_ref.host == *host
                {
                    return ApiError::DuplicateMessage(duplicate.message_ref);
                }
                match code.as_str() {
                    "auth_error" => ApiError::AuthError(message),
                    "bad_request" => ApiError::BadRequest(message),
                    "not_found" => ApiError::NotFound,
                    "conflict" => ApiError::Conflict(message),
                    _ => ApiError::Internal(format!(
                        "Remote federation websocket error from {host} [{code}]: {message}"
                    )),
                }
            }
        }
    }
}
