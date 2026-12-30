//! Signed URLs of the host, which clients upload files with, and download them
//! with if the host serves them itself.

use std::time::Duration;

use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use runelink_types::{asset::AssetId, user::UserRef};
use serde::{Deserialize, Serialize};
use time::OffsetDateTime;

use crate::{
    config::HostConfig,
    error::{ApiError, ApiResult},
    key_manager::KeyManager,
};

/// How long URLs to download files work for new requests. Requests that started
/// before may take longer. It is long enough to open an image from a page that
/// loaded a while ago, or to seek in a long video.
pub const DOWNLOAD_URL_LIFETIME: Duration = Duration::from_secs(24 * 60 * 60);

const UPLOAD_URL_LIFETIME: Duration = Duration::from_secs(5 * 60);

/// When URLs that are signed now expire.
pub fn expiry(lifetime: Duration) -> OffsetDateTime {
    (OffsetDateTime::now_utc() + lifetime)
        .replace_nanosecond(0)
        .expect("0 is a valid nanosecond")
}

/// What a signed URL is for, which is the audience of its token, so that no
/// other token of the host works as one.
#[derive(Clone, Copy, Debug)]
pub enum Operation {
    Upload,
    Download,
}

impl Operation {
    fn audience(self) -> &'static str {
        match self {
            Self::Upload => "runelink-asset-upload",
            Self::Download => "runelink-asset-download",
        }
    }

    fn lifetime(self) -> Duration {
        match self {
            Self::Upload => UPLOAD_URL_LIFETIME,
            Self::Download => DOWNLOAD_URL_LIFETIME,
        }
    }
}

#[derive(Serialize, Deserialize)]
struct UrlClaims {
    aud: String,
    sub: AssetId,
    /// Who the URL was given to, so that its use can be traced to them.
    user: Option<UserRef>,
    exp: i64,
}

#[derive(Clone, Debug)]
pub struct HostUrls {
    api_url: String,
    encoding_key: EncodingKey,
    decoding_key: DecodingKey,
}

impl HostUrls {
    pub fn new(config: &HostConfig, keys: &KeyManager) -> Self {
        Self {
            api_url: config.api_url(),
            encoding_key: keys.private_key.clone(),
            decoding_key: keys.decoding_key.clone(),
        }
    }

    /// A URL for a user, which anyone who has it can use, and when it expires.
    pub fn sign(
        &self,
        operation: Operation,
        asset_id: AssetId,
        user: Option<&UserRef>,
    ) -> ApiResult<(String, OffsetDateTime)> {
        let expires_at = expiry(operation.lifetime());
        let claims = UrlClaims {
            aud: operation.audience().into(),
            sub: asset_id,
            user: user.cloned(),
            exp: expires_at.unix_timestamp(),
        };
        let token = jsonwebtoken::encode(
            &Header::new(Algorithm::EdDSA),
            &claims,
            &self.encoding_key,
        )
        .map_err(|e| ApiError::Internal(format!("signing a URL: {e}")))?;
        Ok((format!("{}/asset_files/{token}", self.api_url), expires_at))
    }

    /// The asset that a URL's token is for, and whom it was given to.
    pub fn verify(
        &self,
        operation: Operation,
        token: &str,
    ) -> ApiResult<(AssetId, Option<UserRef>)> {
        let mut validation = Validation::new(Algorithm::EdDSA);
        validation.set_audience(&[operation.audience()]);
        validation.leeway = 0;
        jsonwebtoken::decode::<UrlClaims>(
            token,
            &self.decoding_key,
            &validation,
        )
        .map(|token| (token.claims.sub, token.claims.user))
        .map_err(|_| ApiError::Forbidden("Invalid or expired URL".into()))
    }
}
