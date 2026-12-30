use runelink_client::ws::{HostError, HostErrorKind};
use runelink_types::{host::Host, ids::RequestId, ws::WsError};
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
    #[error("Remote federation error [{}]: {}", .0.code, .0.message)]
    Remote(Box<WsError>),
}

impl FederationRequestError {
    pub fn into_api_error(self, host: &Host) -> ApiError {
        let unreachable = |message: String| ApiError::PeerUnreachable {
            host: host.clone(),
            message,
        };
        match self {
            FederationRequestError::HostUnavailable { .. } => {
                unreachable(format!("Could not connect to {host}"))
            }
            FederationRequestError::UnsupportedCapability {
                capability,
                ..
            } => ApiError::BadRequest(format!(
                "{host} does not support the {capability} capability"
            )),
            FederationRequestError::Timeout { .. } => unreachable(format!(
                "{host} didn't answer in time, so it may still have done this"
            )),
            FederationRequestError::ChannelClosed { .. } => {
                unreachable(format!(
                    "The connection to {host} closed before it answered, so it may still have done this"
                ))
            }
            FederationRequestError::Remote(error) => remote_error(*error, host),
        }
    }
}

/// The error for a peer's error reply.
fn remote_error(error: WsError, host: &Host) -> ApiError {
    let failed = |reason: String| {
        ApiError::Internal(format!("{host} failed a request: {reason}"))
    };
    let error = match HostError::try_from(error) {
        Ok(error) => error,
        Err(error) => return failed(error.to_string()),
    };
    let HostError {
        kind,
        message,
        details,
    } = error;
    match kind {
        HostErrorKind::Forbidden => ApiError::Forbidden(message),
        HostErrorKind::BadRequest => {
            let field = details
                .as_ref()
                .and_then(|details| details.get("field")?.as_str());
            match field {
                Some(field) => ApiError::InvalidField {
                    field: field.into(),
                    message,
                },
                None => ApiError::BadRequest(message),
            }
        }
        HostErrorKind::NotFound => ApiError::NotFound,
        HostErrorKind::Conflict => ApiError::Conflict(message),
        // The original message is on the peer, like the channel.
        HostErrorKind::DuplicateMessage { message_ref }
            if message_ref.host == *host =>
        {
            ApiError::DuplicateMessage(message_ref)
        }
        HostErrorKind::PeerUnreachable { host } => {
            ApiError::PeerUnreachable { host, message }
        }
        HostErrorKind::Unavailable => {
            ApiError::Unavailable(format!("{host}: {message}"))
        }
        // Including `unauthenticated`, which is about this host's connection
        // rather than the user's login
        kind => failed(format!("{kind:?}: {message}")),
    }
}
