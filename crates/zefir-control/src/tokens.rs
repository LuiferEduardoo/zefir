//! Generation and hashing of API tokens, node enrollment tokens, session secrets
//! and webhook secrets.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

/// Prefix of every API token, so leaked tokens are easy to recognize and scan for.
pub const TOKEN_PREFIX: &str = "zft_";

/// Prefix of every node enrollment token (`zefir-agent enroll --token`).
pub const ENROLL_TOKEN_PREFIX: &str = "zfe_";

/// The operating system's random number generator failed.
#[derive(Debug, thiserror::Error)]
#[error("random number generator failure: {0}")]
pub struct RandomError(String);

fn random<const N: usize>() -> Result<Zeroizing<[u8; N]>, RandomError> {
    let mut bytes = Zeroizing::new([0u8; N]);
    getrandom::fill(bytes.as_mut_slice()).map_err(|e| RandomError(e.to_string()))?;
    Ok(bytes)
}

/// A new API token: `zft_` followed by 256 random bits (base64url).
///
/// # Errors
///
/// Returns [`RandomError`] if the OS random number generator fails.
pub fn generate_token() -> Result<Zeroizing<String>, RandomError> {
    let bytes = random::<32>()?;
    Ok(Zeroizing::new(format!(
        "{TOKEN_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(bytes.as_slice())
    )))
}

/// A new node enrollment token: `zfe_` followed by 256 random bits
/// (base64url). Like API tokens, only its [`hash_token`] is stored.
///
/// # Errors
///
/// Returns [`RandomError`] if the OS random number generator fails.
pub fn generate_enroll_token() -> Result<Zeroizing<String>, RandomError> {
    let bytes = random::<32>()?;
    Ok(Zeroizing::new(format!(
        "{ENROLL_TOKEN_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(bytes.as_slice())
    )))
}

/// A new opaque secret: 256 random bits (base64url, 43 characters). Used for
/// session cookies, CSRF tokens and the first-run setup token.
///
/// # Errors
///
/// Returns [`RandomError`] if the OS random number generator fails.
pub fn generate_secret() -> Result<Zeroizing<String>, RandomError> {
    let bytes = random::<32>()?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(bytes.as_slice())))
}

/// The stored form of a token: its SHA-256. Tokens carry 256 bits of entropy, so a
/// fast hash cannot be brute-forced and lookups stay O(1).
#[must_use]
pub fn hash_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

/// A new webhook signing secret: 256 random bits, hex-encoded (easy to paste into
/// CI secret stores and to use with `openssl dgst -hmac`).
///
/// # Errors
///
/// Returns [`RandomError`] if the OS random number generator fails.
pub fn generate_webhook_secret() -> Result<Zeroizing<String>, RandomError> {
    let bytes = random::<32>()?;
    Ok(Zeroizing::new(hex::encode(bytes.as_slice())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_prefixed_random_and_hash_deterministically() {
        let a = generate_token().unwrap();
        let b = generate_token().unwrap();
        assert!(a.starts_with(TOKEN_PREFIX));
        assert_eq!(a.len(), TOKEN_PREFIX.len() + 43);
        assert_ne!(*a, *b);
        assert_eq!(hash_token(&a), hash_token(&a));
        assert_ne!(hash_token(&a), hash_token(&b));
        assert_eq!(hash_token(&a).len(), 32);
    }

    #[test]
    fn enroll_tokens_have_their_own_prefix() {
        let a = generate_enroll_token().unwrap();
        assert!(a.starts_with(ENROLL_TOKEN_PREFIX));
        assert_eq!(a.len(), ENROLL_TOKEN_PREFIX.len() + 43);
        assert_ne!(*a, *generate_enroll_token().unwrap());
        assert_eq!(hash_token(&a).len(), 32);
    }

    #[test]
    fn secrets_are_random_base64url() {
        let a = generate_secret().unwrap();
        assert_eq!(a.len(), 43);
        assert_ne!(*a, *generate_secret().unwrap());
        assert!(
            a.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        );
    }

    #[test]
    fn webhook_secrets_are_64_hex_chars() {
        let secret = generate_webhook_secret().unwrap();
        assert_eq!(secret.len(), 64);
        assert!(secret.bytes().all(|b| b.is_ascii_hexdigit()));
    }
}
