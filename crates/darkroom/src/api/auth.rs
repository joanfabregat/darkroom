//! Request authentication: bearer tokens and HMAC signatures.
//!
//! Error messages say what was wrong with the request, never anything about the secret.

use axum::http::HeaderMap;
use axum::http::header::AUTHORIZATION;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

use crate::error::{ErrorCode, JobError};

pub(super) const TIMESTAMP_HEADER: &str = "x-darkroom-timestamp";
pub(super) const SIGNATURE_HEADER: &str = "x-darkroom-signature";

fn unauthorized(message: &str) -> JobError {
    JobError::new(ErrorCode::Unauthorized, message)
}

/// `Authorization: Bearer <secret>`. Both sides are hashed first so the comparison
/// takes the same time whatever the token's length, then compared in constant time.
pub(super) fn check_bearer(headers: &HeaderMap, secret: &[u8]) -> Result<(), JobError> {
    let value = headers
        .get(AUTHORIZATION)
        .ok_or_else(|| unauthorized("missing Authorization header"))?;
    let token = parse_bearer(value.as_bytes())
        .ok_or_else(|| unauthorized("malformed Authorization header"))?;
    let given = Sha256::digest(token);
    let expected = Sha256::digest(secret);
    if bool::from(given.as_slice().ct_eq(expected.as_slice())) {
        Ok(())
    } else {
        Err(unauthorized("invalid bearer token"))
    }
}

/// The token of `Bearer <token>` (scheme case-insensitive, per RFC 9110).
fn parse_bearer(value: &[u8]) -> Option<&[u8]> {
    let (scheme, rest) = value.split_at_checked(6)?;
    if !scheme.eq_ignore_ascii_case(b"bearer") || rest.first() != Some(&b' ') {
        return None;
    }
    let token = rest.trim_ascii();
    (!token.is_empty()).then_some(token)
}

/// The HMAC headers, checked for shape and freshness before the body is read.
#[derive(Debug)]
pub(super) struct HmacHeaders {
    /// The timestamp exactly as sent: it is part of the signed message.
    timestamp: String,
    signature: Vec<u8>,
}

/// Parse `X-Darkroom-Timestamp` and `X-Darkroom-Signature: v1=<hex>`, and reject a
/// timestamp more than `tolerance_s` away from `now`.
pub(super) fn hmac_headers(
    headers: &HeaderMap,
    tolerance_s: u64,
    now: i64,
) -> Result<HmacHeaders, JobError> {
    let timestamp = headers
        .get(TIMESTAMP_HEADER)
        .ok_or_else(|| unauthorized("missing X-Darkroom-Timestamp header"))?
        .to_str()
        .ok()
        .filter(|t| (1..=19).contains(&t.len()) && t.bytes().all(|b| b.is_ascii_digit()))
        .ok_or_else(|| unauthorized("malformed X-Darkroom-Timestamp header"))?;
    let ts: i64 = timestamp
        .parse()
        .map_err(|_| unauthorized("malformed X-Darkroom-Timestamp header"))?;
    if (i128::from(now) - i128::from(ts)).unsigned_abs() > u128::from(tolerance_s) {
        return Err(unauthorized(
            "X-Darkroom-Timestamp is outside the allowed window",
        ));
    }
    let signature = headers
        .get(SIGNATURE_HEADER)
        .ok_or_else(|| unauthorized("missing X-Darkroom-Signature header"))?
        .to_str()
        .ok()
        .and_then(|s| s.trim().strip_prefix("v1="))
        .and_then(|hex_sig| hex::decode(hex_sig).ok())
        .ok_or_else(|| unauthorized("malformed X-Darkroom-Signature header"))?;
    Ok(HmacHeaders {
        timestamp: timestamp.to_string(),
        signature,
    })
}

/// Verify `HMAC-SHA256(secret, timestamp + "." + body)` in constant time.
pub(super) fn verify_hmac(secret: &[u8], h: &HmacHeaders, body: &[u8]) -> Result<(), JobError> {
    let mut mac = Hmac::<Sha256>::new_from_slice(secret)
        .map_err(|_| JobError::internal("invalid HMAC key"))?;
    mac.update(h.timestamp.as_bytes());
    mac.update(b".");
    mac.update(body);
    mac.verify_slice(&h.signature)
        .map_err(|_| unauthorized("invalid signature"))
}
