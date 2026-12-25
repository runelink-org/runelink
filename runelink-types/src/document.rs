use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

pub const MAX_DOCUMENT_BYTES: usize = 256 * 1024;

/// The Markdown text of a document channel, which its members read and the
/// server's admins edit. Changing it also changes its channel, which is how
/// clients hear about it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Document {
    pub body: String,
    /// When the text last changed.
    #[serde(with = "time::serde::rfc3339")]
    pub updated_at: OffsetDateTime,
}

/// Replaces a document's text, unless it changed since `expected_updated_at`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct DocumentUpdate {
    #[serde(with = "time::serde::rfc3339")]
    pub expected_updated_at: OffsetDateTime,
    pub body: String,
}
