//! HMAC-SHA256 signatures of deploy webhooks.
//!
//! The sender signs `"<timestamp>.<raw body>"` with the service's webhook secret and
//! sends:
//!
//! - `X-Zefir-Timestamp: <unix seconds>`
//! - `X-Zefir-Signature: sha256=<lowercase hex HMAC>`
//!
//! A request is accepted only if the timestamp is within [`MAX_SKEW`] of the server
//! clock and the signature matches (compared in constant time). The caller then
//! records the signature as a nonce, so a captured request cannot be replayed
//! within the window, and the window makes older captures useless.

use std::time::Duration;

use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use subtle::ConstantTimeEq;
use thiserror::Error;
use zefir_domain::Timestamp;

/// Header carrying the signing time, in Unix seconds.
pub const TIMESTAMP_HEADER: &str = "x-zefir-timestamp";
/// Header carrying `sha256=<hex>`.
pub const SIGNATURE_HEADER: &str = "x-zefir-signature";
/// Maximum distance between the signing time and the server clock.
pub const MAX_SKEW: Duration = Duration::from_secs(300);

/// Why a webhook was rejected. Callers answer `401` for all of them, without
/// detail, so the response leaks nothing useful to an attacker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum WebhookError {
    /// A required header is missing.
    #[error("missing header {0}")]
    MissingHeader(&'static str),
    /// The timestamp is not an integer.
    #[error("malformed timestamp")]
    MalformedTimestamp,
    /// The signature is not `sha256=<64 hex chars>`.
    #[error("malformed signature")]
    MalformedSignature,
    /// The timestamp is outside the accepted window.
    #[error("timestamp outside the accepted window")]
    Expired,
    /// The signature does not match.
    #[error("signature mismatch")]
    BadSignature,
    /// The same signed request was already accepted.
    #[error("replayed request")]
    Replayed,
    /// The service is unknown or has no webhook secret.
    #[error("unknown service or no webhook secret")]
    UnknownService,
}

fn mac(secret: &[u8], timestamp: &str, body: &[u8]) -> Hmac<Sha256> {
    // HMAC accepts keys of any length, so this cannot fail.
    let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(secret)
        .unwrap_or_else(|_| unreachable!("HMAC accepts any key length"));
    mac.update(timestamp.as_bytes());
    mac.update(b".");
    mac.update(body);
    mac
}

/// Computes the `X-Zefir-Signature` value for a request.
#[must_use]
pub fn sign(secret: &[u8], timestamp: i64, body: &[u8]) -> String {
    let tag = mac(secret, &timestamp.to_string(), body)
        .finalize()
        .into_bytes();
    format!("sha256={}", hex::encode(tag))
}

/// Verifies a signed request at time `now`.
///
/// # Errors
///
/// Returns the reason the request must be rejected.
pub fn verify(
    secret: &[u8],
    timestamp: &str,
    signature: &str,
    body: &[u8],
    now: Timestamp,
) -> Result<(), WebhookError> {
    let sent: i64 = timestamp
        .trim()
        .parse()
        .map_err(|_| WebhookError::MalformedTimestamp)?;
    let skew = (now.as_millis() / 1_000).abs_diff(sent);
    if skew > MAX_SKEW.as_secs() {
        return Err(WebhookError::Expired);
    }
    let provided = signature
        .trim()
        .strip_prefix("sha256=")
        .and_then(|h| hex::decode(h).ok())
        .filter(|bytes| bytes.len() == 32)
        .ok_or(WebhookError::MalformedSignature)?;
    let expected = mac(secret, timestamp.trim(), body).finalize().into_bytes();
    if bool::from(expected.as_slice().ct_eq(&provided)) {
        Ok(())
    } else {
        Err(WebhookError::BadSignature)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"0123456789abcdef0123456789abcdef";
    const NOW: i64 = 1_800_000_000;

    fn now() -> Timestamp {
        Timestamp::from_millis(NOW * 1_000)
    }

    #[test]
    fn accepts_a_valid_signature() {
        let body = br#"{"image":"ghcr.io/acme/api:1"}"#;
        let signature = sign(SECRET, NOW, body);
        assert!(signature.starts_with("sha256=") && signature.len() == 7 + 64);
        assert_eq!(
            verify(SECRET, &NOW.to_string(), &signature, body, now()),
            Ok(())
        );
    }

    #[test]
    fn matches_openssl() {
        // printf '%s' '1800000000.{}' | openssl dgst -sha256 -hmac secret
        assert_eq!(
            sign(b"secret", NOW, b"{}"),
            "sha256=bb7079132825ac793cea8c013c1dd24d926b9b02132245b10588d9e5c0df70d7"
        );
    }

    #[test]
    fn rejects_tampering() {
        let signature = sign(SECRET, NOW, b"body");
        let ts = NOW.to_string();
        assert_eq!(
            verify(SECRET, &ts, &signature, b"other body", now()),
            Err(WebhookError::BadSignature)
        );
        assert_eq!(
            verify(b"another secret", &ts, &signature, b"body", now()),
            Err(WebhookError::BadSignature)
        );
        // The timestamp is part of the signed message.
        let shifted = (NOW + 1).to_string();
        assert_eq!(
            verify(SECRET, &shifted, &signature, b"body", now()),
            Err(WebhookError::BadSignature)
        );
    }

    #[test]
    fn enforces_the_time_window_both_ways() {
        for (sent, ok) in [
            (NOW - 300, true),
            (NOW - 301, false),
            (NOW + 300, true),
            (NOW + 301, false),
        ] {
            let signature = sign(SECRET, sent, b"x");
            let result = verify(SECRET, &sent.to_string(), &signature, b"x", now());
            assert_eq!(result.is_ok(), ok, "{sent}");
            if !ok {
                assert_eq!(result, Err(WebhookError::Expired));
            }
        }
    }

    #[test]
    fn rejects_malformed_headers() {
        let signature = sign(SECRET, NOW, b"x");
        assert_eq!(
            verify(SECRET, "soon", &signature, b"x", now()),
            Err(WebhookError::MalformedTimestamp)
        );
        for bad in ["", "sha1=abcd", "sha256=zz", &signature[..20], "sha256="] {
            assert_eq!(
                verify(SECRET, &NOW.to_string(), bad, b"x", now()),
                Err(WebhookError::MalformedSignature),
                "{bad:?}"
            );
        }
    }
}
