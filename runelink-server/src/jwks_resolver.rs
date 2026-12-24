#![allow(dead_code)]

use std::collections::HashMap;

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use runelink_types::{FederationClaims, Host, PublicJwk};
use serde::Deserialize;
use time::{Duration, OffsetDateTime};

use crate::{
    error::{ApiError, ApiResult},
    state::AppState,
};

const CACHE_TTL: Duration = Duration::minutes(10);
// The issuer is unverified, so what it can make this host store is limited.
const MAX_CACHED_ISSUERS: usize = 1024;
const MAX_RESPONSE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct CachedJwks {
    fetched_at: OffsetDateTime,
    // kid -> raw public key bytes (currently ed25519 raw 32 bytes)
    keys_by_kid: HashMap<String, Vec<u8>>,
}

#[derive(Debug, Deserialize)]
struct JwksResponse {
    keys: Vec<PublicJwk>,
}

#[derive(Deserialize)]
struct IssOnly {
    iss: String,
}

fn parse_iss_unverified(token: &str) -> ApiResult<String> {
    // We need `iss` to locate the JWKS before we can verify the signature.
    let parts: Vec<&str> = token.split('.').collect();
    if parts.len() != 3 {
        return Err(ApiError::AuthError("invalid JWT format".into()));
    }
    let payload = URL_SAFE_NO_PAD.decode(parts[1]).map_err(|e| {
        ApiError::AuthError(format!("invalid JWT payload: {e}"))
    })?;
    let parsed: IssOnly = serde_json::from_slice(&payload).map_err(|e| {
        ApiError::AuthError(format!("invalid JWT payload json: {e}"))
    })?;
    Ok(parsed.iss)
}

async fn fetch_jwks(state: &AppState, issuer: &Host) -> ApiResult<CachedJwks> {
    let url = format!(
        "{}/.well-known/jwks.json",
        issuer.api_url(state.config.secure)
    );
    // Only logged, since the issuer is unverified and its response must not
    // reach whoever sent the token.
    let failed = |reason: String| {
        log::warn!("Failed fetching JWKS from {issuer}: {reason}");
        ApiError::AuthError("could not fetch the issuer's signing keys".into())
    };
    // The HTTP client's resolver checks host names, but not literal IPs.
    if !state.peer_policy.allows_literal(issuer) {
        return Err(failed("the peer policy refuses its address".into()));
    }
    let mut response = state
        .http_client
        .get(url)
        .send()
        .await
        .map_err(|e| failed(e.to_string()))?;
    let status = response.status();
    if !status.is_success() {
        return Err(failed(status.to_string()));
    }
    let mut body = Vec::new();
    while let Some(chunk) =
        response.chunk().await.map_err(|e| failed(e.to_string()))?
    {
        if body.len() + chunk.len() > MAX_RESPONSE_BYTES {
            return Err(failed("the response is too large".into()));
        }
        body.extend_from_slice(&chunk);
    }
    let jwks: JwksResponse =
        serde_json::from_slice(&body).map_err(|e| failed(e.to_string()))?;

    let mut keys_by_kid = HashMap::new();
    for key in jwks.keys {
        // For now we only support Ed25519 OKP keys as produced by KeyManager.
        // Future: validate kty/crv/alg/use_ and support rotation.
        let pub_bytes = URL_SAFE_NO_PAD
            .decode(key.x)
            .map_err(|e| failed(e.to_string()))?;
        keys_by_kid.insert(key.kid, pub_bytes);
    }

    Ok(CachedJwks {
        fetched_at: OffsetDateTime::now_utc(),
        keys_by_kid,
    })
}

async fn get_cached_jwks(
    state: &AppState,
    issuer: &Host,
) -> ApiResult<CachedJwks> {
    // Simple time-based cache. This will be expanded later with better
    // negative caching and rotation support.
    let is_fresh = |entry: &CachedJwks| {
        entry.fetched_at + CACHE_TTL > OffsetDateTime::now_utc()
    };
    {
        let cache = state.jwks_cache.read().await;
        if let Some(entry) = cache.get(issuer)
            && is_fresh(entry)
        {
            return Ok(entry.clone());
        }
    }

    let fetched = fetch_jwks(state, issuer).await?;
    {
        let mut cache = state.jwks_cache.write().await;
        cache.retain(|_, entry| is_fresh(entry));
        if cache.len() < MAX_CACHED_ISSUERS {
            cache.insert(issuer.clone(), fetched.clone());
        }
    }
    Ok(fetched)
}

fn select_public_key_bytes<'a>(
    cached: &'a CachedJwks,
    kid: Option<&str>,
) -> ApiResult<&'a [u8]> {
    if let Some(kid) = kid {
        return cached
            .keys_by_kid
            .get(kid)
            .map(|v| v.as_slice())
            .ok_or_else(|| ApiError::AuthError("unknown jwk kid".into()));
    }

    if cached.keys_by_kid.len() == 1 {
        return Ok(cached.keys_by_kid.values().next().unwrap().as_slice());
    }

    Err(ApiError::AuthError(
        "missing kid and multiple jwks keys available".into(),
    ))
}

/// Validate a federation JWT, which authenticates the calling host, by
/// discovering the issuer's JWKS via `{iss}/.well-known/jwks.json`. Returns
/// the issuing host.
///
/// Notes:
/// - This does an **unverified** parse of `iss` from the JWT payload solely to
///   locate the JWKS. Signature and claim validation happens after the key is
///   fetched.
/// - Audience enforcement is performed via `expected_audience`.
pub async fn decode_federation_jwt(
    state: &AppState,
    token: &str,
    expected_audience: &str,
) -> ApiResult<Host> {
    let header = jsonwebtoken::decode_header(token)
        .map_err(|e| ApiError::AuthError(format!("invalid JWT header: {e}")))?;
    let iss = parse_iss_unverified(token)?;
    // Keys are only fetched from a host's exact API URL.
    let issuer =
        Host::from_api_url(&iss, state.config.secure).ok_or_else(|| {
            ApiError::AuthError(
                "federation issuer is not a host's API URL".into(),
            )
        })?;

    let cached = get_cached_jwks(state, &issuer).await?;
    let pub_bytes = select_public_key_bytes(&cached, header.kid.as_deref())?;

    if pub_bytes.len() != 32 {
        return Err(ApiError::AuthError(
            "invalid jwks ed25519 key length".into(),
        ));
    }
    let decoding_key = DecodingKey::from_ed_der(pub_bytes);

    let mut validation = Validation::new(Algorithm::EdDSA);
    validation.set_audience(&[expected_audience]);
    validation.set_issuer(&[iss.as_str()]);

    jsonwebtoken::decode::<FederationClaims>(token, &decoding_key, &validation)
        .map_err(|_| ApiError::AuthError("invalid or expired token".into()))?;
    Ok(issuer)
}
