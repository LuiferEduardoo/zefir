//! Secrets: environment variable names, references and sealed (encrypted) values.
//!
//! Plaintext secret values only exist transiently in [`SecretValue`], whose `Debug`
//! implementation never prints the content.

use std::fmt;
use std::str::FromStr;

use crate::{ProjectId, SecretId, ServiceId, Timestamp, ValidationError};

/// The name of an environment variable (`[A-Za-z_][A-Za-z0-9_]*`, at most 128 chars).
///
/// Used both for plain environment variables and for secret keys.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct EnvKey(String);

impl EnvKey {
    /// Validates and wraps an environment variable name.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if `value` is not a valid variable name.
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        let valid_start = value
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphabetic() || c == '_');
        let valid_rest = value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_');
        if !valid_start || !valid_rest || value.len() > 128 {
            return Err(ValidationError::new(
                "environment variable name",
                value,
                "must match [A-Za-z_][A-Za-z0-9_]* and be at most 128 characters",
            ));
        }
        Ok(Self(value))
    }

    /// Returns the name as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for EnvKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for EnvKey {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// A reference from a service to a secret, injected as an environment variable.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct SecretRef {
    /// The secret key, which is also the environment variable name in the container.
    pub key: EnvKey,
}

/// Who a secret belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecretScope {
    /// Shared by every service of a project.
    Project(ProjectId),
    /// Visible to a single service (overrides a project secret with the same key).
    Service(ServiceId),
}

/// An encrypted secret value as produced by a [`crate::ports::SecretCipher`].
#[derive(Clone, PartialEq, Eq)]
pub struct SealedSecret {
    /// The nonce used for this value (unique per encryption).
    pub nonce: Vec<u8>,
    /// The authenticated ciphertext.
    pub ciphertext: Vec<u8>,
}

impl fmt::Debug for SealedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SealedSecret")
            .field("nonce_len", &self.nonce.len())
            .field("ciphertext_len", &self.ciphertext.len())
            .finish()
    }
}

/// A plaintext secret value. Its `Debug` output is always redacted.
#[derive(Clone, PartialEq, Eq)]
pub struct SecretValue(Vec<u8>);

impl SecretValue {
    /// Wraps plaintext bytes.
    #[must_use]
    pub fn new(bytes: impl Into<Vec<u8>>) -> Self {
        Self(bytes.into())
    }

    /// Exposes the plaintext. Call only at the point of use (container creation).
    #[must_use]
    pub fn expose(&self) -> &[u8] {
        &self.0
    }
}

impl fmt::Debug for SecretValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretValue(<redacted>)")
    }
}

/// A stored, encrypted secret.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Secret {
    /// Identifier.
    pub id: SecretId,
    /// Owner of the secret.
    pub scope: SecretScope,
    /// Environment variable name.
    pub key: EnvKey,
    /// The encrypted value.
    pub sealed: SealedSecret,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last update time.
    pub updated_at: Timestamp,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_keys_follow_shell_rules() {
        for ok in ["DATABASE_URL", "_X", "a1"] {
            assert!(EnvKey::new(ok).is_ok(), "{ok}");
        }
        for bad in ["", "1A", "A-B", "A B", "Á"] {
            assert!(EnvKey::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn secret_material_is_never_printed() {
        let value = SecretValue::new("hunter2");
        assert!(!format!("{value:?}").contains("hunter2"));
        let sealed = SealedSecret {
            nonce: vec![1, 2, 3],
            ciphertext: b"opaque".to_vec(),
        };
        assert!(!format!("{sealed:?}").contains("111"));
        assert!(format!("{sealed:?}").contains("ciphertext_len: 6"));
    }
}
