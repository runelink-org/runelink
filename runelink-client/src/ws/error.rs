use std::{error::Error as StdError, sync::Arc};

use runelink_types::{
    capability::Capability,
    host::Host,
    message::{DuplicateMessage, MessageRef},
    ws::{UnreachablePeer, WsError},
};
use serde::Deserialize;
use serde_json::Value;
use thiserror::Error;

/// A source error, shared so that one failure can be reported to several
/// callers.
pub type Cause = Arc<dyn StdError + Send + Sync>;

/// Why a connection or request failed, or a problem outside of any one
/// request reported by [`super::Connection::errors`].
#[derive(Clone, Debug, Error)]
#[non_exhaustive]
pub enum Error {
    /// The host replied to a request with an error. An
    /// `unsupported_capability` reply is [`Error::UnsupportedCapability`]
    /// instead.
    #[error("{0}")]
    Host(HostError),

    /// The host rejected capability negotiation, or this client rejected the
    /// host's reply. Reconnecting will not help until one side is updated, so
    /// automatic reconnection stops.
    #[error("{host} is incompatible with this client{}", suffix(reason))]
    IncompatibleHost {
        /// The host, or the websocket URL without its credentials, query, or
        /// fragment for URL connections
        host: String,
        reason: String,
    },

    /// A request needs a capability that this client does not offer, or that
    /// the host did not agree to. It fails without closing the connection.
    #[error("{}", unsupported_message(host, capability, issue.as_deref()))]
    UnsupportedCapability {
        host: String,
        capability: Capability,
        /// Why the host did not agree to it, or `None` when this client lacks
        /// it
        issue: Option<String>,
    },

    /// The websocket closed or could not open.
    #[error("WebSocket closed ({code}){}", suffix(reason))]
    Connection {
        code: u16,
        reason: String,
        #[source]
        cause: Option<Cause>,
    },

    /// [`super::Connection::disconnect`] cancelled the call, or there was no
    /// connection to send the request on.
    #[error("WebSocket disconnected")]
    Disconnected,

    /// A request could not be encoded, so it was not sent.
    #[error("Invalid request: {cause}")]
    InvalidRequest { cause: Cause },

    /// The host sent a message this client cannot use.
    #[error("{reason}")]
    Protocol {
        reason: String,
        #[source]
        cause: Option<Cause>,
    },
}

/// An error reply from the host, the same over HTTP and websockets.
#[derive(Clone, Debug, Error)]
#[error("{message}")]
pub struct HostError {
    pub kind: HostErrorKind,
    /// Written by the host for people to read
    pub message: String,
    /// More about the error, such as the `field` of a request that is invalid
    pub details: Option<Value>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HostErrorKind {
    /// The request needs a login, or its credentials are wrong, expired, or
    /// revoked (`unauthenticated`).
    Unauthenticated,
    /// The user isn't allowed to do this, such as an action that needs a server
    /// admin (`forbidden`).
    Forbidden,
    /// The host rejected the request as invalid (`bad_request`).
    BadRequest,
    /// A resource the request names does not exist, or the user may not know
    /// that it does (`not_found`).
    NotFound,
    /// The request conflicts with the resource's current state, such as an
    /// edit of an outdated version or a duplicate (`conflict`).
    Conflict,
    /// The author already sent a message with the new message's idempotency
    /// key, so it wasn't sent again (`duplicate_message`).
    DuplicateMessage { message_ref: MessageRef },
    /// The host could not reach a peer host that the request needs, or got no
    /// answer from it in time, so that it may still have carried out the
    /// request (`peer_unreachable`).
    PeerUnreachable { host: Host },
    /// The host can't do this right now, so try again (`unavailable`).
    Unavailable,
    /// The host failed to complete the request (`internal_error`), or replied
    /// with an error code this client does not know.
    Internal { code: String },
}

impl Error {
    pub(super) fn connection(code: u16, reason: impl Into<String>) -> Self {
        Self::Connection {
            code,
            reason: reason.into(),
            cause: None,
        }
    }

    pub(super) fn protocol(reason: impl Into<String>) -> Self {
        Self::Protocol {
            reason: reason.into(),
            cause: None,
        }
    }

    /// The error for a host's error reply, by its code.
    pub(super) fn from_reply(
        error: WsError,
        host: &str,
        capability: Capability,
    ) -> Self {
        if error.code == "unsupported_capability" {
            return Self::UnsupportedCapability {
                host: host.into(),
                capability,
                issue: Some(error.message),
            };
        }
        match HostError::try_from(error) {
            Ok(error) => Self::Host(error),
            Err(InvalidDetails(code)) => {
                Self::protocol(format!("Invalid details in a {code} error"))
            }
        }
    }
}

/// An error reply lacks the details that its code comes with.
#[derive(Clone, Debug, Error)]
#[error("invalid details in a {0} error")]
pub struct InvalidDetails(String);

impl TryFrom<WsError> for HostError {
    type Error = InvalidDetails;

    /// The error by its code.
    fn try_from(error: WsError) -> Result<Self, InvalidDetails> {
        fn details<'a, T: Deserialize<'a>>(
            error: &'a WsError,
        ) -> Result<T, InvalidDetails> {
            error
                .details
                .as_ref()
                .and_then(|details| T::deserialize(details).ok())
                .ok_or_else(|| InvalidDetails(error.code.clone()))
        }
        let kind = match error.code.as_str() {
            "unauthenticated" => HostErrorKind::Unauthenticated,
            "forbidden" => HostErrorKind::Forbidden,
            "bad_request" => HostErrorKind::BadRequest,
            "not_found" => HostErrorKind::NotFound,
            "conflict" => HostErrorKind::Conflict,
            DuplicateMessage::CODE => HostErrorKind::DuplicateMessage {
                message_ref: details::<DuplicateMessage>(&error)?.message_ref,
            },
            UnreachablePeer::CODE => HostErrorKind::PeerUnreachable {
                host: details::<UnreachablePeer>(&error)?.host,
            },
            "unavailable" => HostErrorKind::Unavailable,
            code => HostErrorKind::Internal { code: code.into() },
        };
        Ok(Self {
            kind,
            message: error.message,
            details: error.details,
        })
    }
}

fn suffix(reason: &str) -> String {
    if reason.is_empty() {
        String::new()
    } else {
        format!(": {reason}")
    }
}

fn unsupported_message(
    host: &str,
    capability: &Capability,
    issue: Option<&str>,
) -> String {
    match issue {
        Some(issue) => format!("{host}: {issue}"),
        None => {
            format!("This client does not support the {capability} capability")
        }
    }
}

/// The connection options were invalid.
#[derive(Clone, Debug, Error)]
#[error("{0}")]
pub struct OptionsError(pub(super) String);

#[cfg(test)]
mod tests {
    use runelink_types::{
        capability::Capability,
        host::Host,
        message::{DuplicateMessage, MessageId, MessageRef},
        ws::WsError,
    };

    use super::{Error, HostErrorKind};

    fn reply(details: Option<serde_json::Value>) -> Error {
        let error = WsError {
            code: DuplicateMessage::CODE.into(),
            message: "duplicate".into(),
            details,
        };
        Error::from_reply(error, "host.example", Capability::MessagesCreate)
    }

    #[test]
    fn duplicate_message_errors_name_the_original_message() {
        let message_ref = MessageRef::new(
            Host::parse("host.example").unwrap(),
            MessageId::new(),
        );
        let details = serde_json::to_value(DuplicateMessage {
            message_ref: message_ref.clone(),
        })
        .unwrap();
        let Error::Host(error) = reply(Some(details)) else {
            panic!("expected a host error");
        };
        assert_eq!(error.kind, HostErrorKind::DuplicateMessage { message_ref });
        assert!(matches!(reply(None), Error::Protocol { .. }));
    }
}
