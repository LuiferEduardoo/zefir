//! The secret encryption port (implemented with XChaCha20-Poly1305 in
//! `zefir_adapters::crypto`).

use thiserror::Error;

use crate::{SealedSecret, SecretValue};

/// Failure to encrypt or decrypt a secret. Never carries plaintext.
#[derive(Debug, Error)]
pub enum CipherError {
    /// The ciphertext, nonce or associated data does not authenticate.
    #[error("secret failed authentication (wrong key or tampered data)")]
    Authentication,
    /// Any other failure (bad key material, RNG failure...).
    #[error("cipher failure: {0}")]
    Other(String),
}

/// Authenticated encryption of secret values at rest.
///
/// `associated_data` binds a ciphertext to its context (for example its scope and key)
/// so a sealed value cannot be swapped between rows.
#[cfg_attr(feature = "mocks", mockall::automock)]
pub trait SecretCipher: Send + Sync {
    /// Encrypts `plaintext` with a fresh nonce.
    ///
    /// # Errors
    ///
    /// Returns a [`CipherError`] if encryption fails.
    fn seal(
        &self,
        plaintext: &SecretValue,
        associated_data: &[u8],
    ) -> Result<SealedSecret, CipherError>;

    /// Decrypts and authenticates a sealed value.
    ///
    /// # Errors
    ///
    /// Returns [`CipherError::Authentication`] if the value was tampered with or
    /// sealed with another key or associated data.
    fn open(
        &self,
        sealed: &SealedSecret,
        associated_data: &[u8],
    ) -> Result<SecretValue, CipherError>;
}

/// Hashes and verifies passwords (a slow, salted, memory-hard function such as
/// Argon2id). CPU-bound: callers run it off the async executor.
#[cfg_attr(feature = "mocks", mockall::automock)]
pub trait PasswordHasher: Send + Sync {
    /// Hashes a password into a self-describing string (PHC format).
    ///
    /// # Errors
    ///
    /// Returns [`CipherError`] if hashing fails (RNG failure, bad parameters).
    fn hash(&self, password: &SecretValue) -> Result<String, CipherError>;
    /// `true` if `password` matches `hash`. A malformed hash is `false`.
    fn verify(&self, password: &SecretValue, hash: &str) -> bool;
}
