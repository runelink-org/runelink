use reqwest::StatusCode;
use runelink_types::{capability::Capability, ws::WsError};
use serde_json::Value;
use thiserror::Error;

use crate::ws::{HostError, HostErrorKind};

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Error, Debug)]
pub enum Error {
    #[error("request error: {0}")]
    Reqwest(#[from] reqwest::Error),

    /// The host replied with an error.
    #[error("{error}")]
    Host {
        status: StatusCode,
        error: HostError,
    },

    /// An error that isn't written as hosts do, such as from a proxy.
    #[error("unexpected status {0}: {1}")]
    Status(StatusCode, String),

    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("This client does not support the {0} capability")]
    UnsupportedCapability(Capability),
}

impl Error {
    /// Whether the host replied with this kind of error.
    pub fn is_host_error(&self, kind: &HostErrorKind) -> bool {
        matches!(self, Self::Host { error, .. } if error.kind == *kind)
    }

    pub(crate) fn from_status(status: StatusCode, body: String) -> Self {
        #[derive(serde::Deserialize)]
        struct CapabilityError {
            code: String,
            message: String,
            capability: Capability,
            supported_versions:
                Vec<runelink_types::capability::CapabilityVersion>,
        }
        #[derive(serde::Deserialize)]
        struct ErrorBody {
            error: String,
            code: String,
            details: Option<Value>,
        }
        if let Ok(ErrorBody {
            error: message,
            code,
            details,
        }) = serde_json::from_str(&body)
        {
            let error = WsError {
                code,
                message,
                details,
            };
            return Self::Host {
                status,
                error: error.into(),
            };
        }
        if let Ok(error) = serde_json::from_str::<CapabilityError>(&body)
            && error.code == "unsupported_capability"
        {
            return Self::Status(
                status,
                format!(
                    "{}; {} host versions: {:?}",
                    error.message, error.capability, error.supported_versions
                ),
            );
        }
        Self::Status(status, body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_message_errors_name_the_original_message() {
        let body = r#"{"error":"duplicate","code":"duplicate_message","details":{"message_ref":{"host":"peer.example","id":"00000000-0000-4000-8000-000000000001"}}}"#;
        let error = Error::from_status(StatusCode::CONFLICT, body.into());
        assert!(
            matches!(
                &error,
                Error::Host { error: HostError {
                    kind: HostErrorKind::DuplicateMessage { message_ref },
                    ..
                }, .. } if message_ref.host.as_str() == "peer.example"
            ),
            "{error:?}"
        );
        assert!(matches!(
            Error::from_status(StatusCode::CONFLICT, r#"{"error":"x"}"#.into()),
            Error::Status(..)
        ));
    }

    #[test]
    fn capability_errors_are_readable_and_legacy_errors_are_preserved() {
        let body = r#"{"code":"unsupported_capability","message":"host needs updating","capability":"messages.read","supported_versions":["2026.10.16"]}"#;
        let error = Error::from_status(StatusCode::BAD_REQUEST, body.into());
        assert!(error.to_string().contains("host needs updating"));
        assert!(
            error
                .to_string()
                .contains("messages.read host versions: [2026.10.16]")
        );
        for body in [
            "legacy error",
            r#"{"code":"unsupported_capability","message":"old"}"#,
        ] {
            let Error::Status(_, message) =
                Error::from_status(StatusCode::BAD_REQUEST, body.into())
            else {
                panic!("expected status error")
            };
            assert_eq!(message, body);
        }
    }
}
