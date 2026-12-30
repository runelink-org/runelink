use std::fmt;

use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

pub use crate::ids::{AssetId, AssetRef};

/// The most assets that can be attached to a message.
pub const MAX_ATTACHMENTS: usize = 10;

/// The most assets to get URLs for at once.
pub const MAX_ASSET_URLS: usize = 1000;

pub const MAX_ASSET_NAME_BYTES: usize = 255;
pub const MAX_CONTENT_TYPE_BYTES: usize = 255;

/// The content type of files whose type isn't known.
pub const DEFAULT_CONTENT_TYPE: &str = "application/octet-stream";

/// A file in the asset store of a channel. Whoever can read the channel can
/// download it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Asset {
    pub id: AssetId,
    /// The file's name, which is never a path.
    pub name: String,
    /// What the uploader said the file is, which nothing checks.
    pub content_type: String,
    /// In bytes.
    pub size: u64,
}

/// A file to upload.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct NewAsset {
    pub name: String,
    pub content_type: String,
    /// In bytes. An upload of any other size is refused.
    pub size: u64,
}

impl NewAsset {
    /// Fails with the name of the field that is invalid, and why it is.
    pub fn validate(&self) -> Result<(), (&'static str, String)> {
        if !is_file_name(&self.name) {
            let error = format!(
                "File names must be 1 to {MAX_ASSET_NAME_BYTES} bytes, \
                 without slashes, control characters, or text direction \
                 changes"
            );
            return Err(("name", error));
        }
        if !is_content_type(&self.content_type) {
            let error = "Content types must be like \"image/png\", with \
                         optional parameters";
            return Err(("content_type", error.into()));
        }
        Ok(())
    }
}

/// A limit that host admins can change.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AssetLimit {
    pub bytes: u64,
    /// Whether it is the host's default, which its configuration sets.
    pub is_default: bool,
}

/// How much a user can upload to a host.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct UserAssetLimits {
    /// For each file.
    pub file_size: AssetLimit,
    /// For each day, in UTC.
    pub daily_upload: AssetLimit,
    /// What counts towards the daily limit so far. Small files count as a few
    /// KiB.
    pub uploaded_today_bytes: u64,
}

/// How much an asset store can hold.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct AssetStoreLimits {
    /// In bytes, or none without a limit, which is the default.
    pub total_size: Option<u64>,
    /// What counts towards the limit now. Small files count as a few KiB.
    pub used_bytes: u64,
}

/// Changes to a user's limits, in bytes. Omitted ones are unchanged, and null
/// restores the host's default.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct UserAssetLimitsUpdate {
    #[serde(
        default,
        deserialize_with = "crate::edit::nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub file_size: Option<Option<u64>>,
    #[serde(
        default,
        deserialize_with = "crate::edit::nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub daily_upload: Option<Option<u64>>,
}

/// Like [`UserAssetLimitsUpdate`], for an asset store. Null removes the limit.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AssetStoreLimitsUpdate {
    #[serde(
        default,
        deserialize_with = "crate::edit::nullable_patch",
        skip_serializing_if = "Option::is_none"
    )]
    pub total_size: Option<Option<u64>>,
}

/// A size for people, such as "1.5 MiB".
pub fn format_size(bytes: u64) -> String {
    let mut size = bytes as f64;
    let mut unit = "bytes";
    for larger_unit in ["KiB", "MiB", "GiB"] {
        if size < 1024.0 {
            break;
        }
        size /= 1024.0;
        unit = larger_unit;
    }
    // Whole bytes, and at most one decimal of others
    format!("{} {unit}", (size * 10.0).round() / 10.0)
}

/// Whether a name can be saved as a file in a directory, whichever one it is.
/// Hosts check this, but clients should before using the name of a file from a
/// host as a path.
pub fn is_file_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..")
        && name.len() <= MAX_ASSET_NAME_BYTES
        && !name.contains(|c: char| {
            matches!(c, '/' | '\\') || c.is_control() || changes_direction(c)
        })
}

/// Whether a character changes the direction of the text after it, which could
/// make "gnp.exe" show as "exe.png".
fn changes_direction(c: char) -> bool {
    matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
}

/// Whether text is a media type that can be sent as an HTTP header.
fn is_content_type(text: &str) -> bool {
    let is_token = |token: &str| {
        !token.is_empty()
            && token
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"!#$&-^_.+".contains(&b))
    };
    let essence = text.split(';').next().unwrap_or_default().trim_end();
    text.len() <= MAX_CONTENT_TYPE_BYTES
        && text.bytes().all(|b| matches!(b, b' '..=b'~'))
        && essence
            .split_once('/')
            .is_some_and(|(kind, subtype)| is_token(kind) && is_token(subtype))
}

/// Where to upload a new asset's file, with a `PUT` request whose body is the
/// file. The asset can be used once the upload is completed.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AssetUpload {
    pub asset: Asset,
    /// Works without logging in, so it must be kept secret.
    pub url: String,
    /// When the URL stops working for new requests.
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

/// Where to download an asset's file, which supports ranges.
#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AssetUrl {
    pub asset_id: AssetId,
    /// Works without logging in, so it must be kept secret.
    pub url: String,
    /// When the URL stops working for new requests.
    #[serde(with = "time::serde::rfc3339")]
    pub expires_at: OffsetDateTime,
}

/// URLs to download attachments of messages with, without asking for them.
/// Clients can still ask for those of any others.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct AssetUrls {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub asset_urls: Vec<AssetUrl>,
    /// Assets whose URLs take longer to sign, so they follow in an
    /// `AssetUrlsUpdated`, unless that fails. It can arrive just before a reply
    /// that has these. Replies only have them if their request allowed it, and
    /// wait for the URLs otherwise.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub deferred_asset_urls: Vec<AssetId>,
}

/// A message or a page of them, with the URLs of their attachments next to it.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct WithAssetUrls<T> {
    #[serde(flatten)]
    pub content: T,
    #[serde(flatten)]
    pub urls: AssetUrls,
}

// Hosts log requests and replies, which must not have working URLs

impl fmt::Debug for AssetUpload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AssetUpload")
            .field("asset", &self.asset)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

impl fmt::Debug for AssetUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AssetUrl")
            .field("asset_id", &self.asset_id)
            .field("expires_at", &self.expires_at)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_cannot_leave_their_directory() {
        for name in ["photo.png", "Résumé (1).pdf", "...", ".env", "a:b"] {
            assert!(is_file_name(name), "{name}");
        }
        let long = "a".repeat(MAX_ASSET_NAME_BYTES + 1);
        for name in [
            "",
            ".",
            "..",
            "a/b",
            "..\\a",
            "/a",
            "a\nb",
            "a\0",
            "a\u{202e}gnp.exe",
            &long,
        ] {
            assert!(!is_file_name(name), "{name:?}");
        }
    }

    #[test]
    fn content_types_are_safe_headers() {
        for content_type in [
            "image/png",
            "image/svg+xml",
            "text/plain; charset=utf-8",
            DEFAULT_CONTENT_TYPE,
        ] {
            assert!(is_content_type(content_type), "{content_type}");
        }
        for content_type in
            ["", "png", "/png", "image/", "a b/c", "a/b\r\nx: y", "a/é"]
        {
            assert!(!is_content_type(content_type), "{content_type:?}");
        }
    }

    #[test]
    fn urls_stay_out_of_logs() {
        let url = AssetUrl {
            asset_id: AssetId::new(),
            url: "https://a.com/?token=secret".into(),
            expires_at: OffsetDateTime::UNIX_EPOCH,
        };
        assert!(!format!("{url:?}").contains("secret"));
        let upload = AssetUpload {
            asset: Asset {
                id: url.asset_id,
                name: "a".into(),
                content_type: DEFAULT_CONTENT_TYPE.into(),
                size: 1,
            },
            url: url.url,
            expires_at: url.expires_at,
        };
        assert!(!format!("{upload:?}").contains("secret"));
    }
}
