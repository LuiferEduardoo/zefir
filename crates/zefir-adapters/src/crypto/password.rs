//! [`PasswordHasher`] implemented with Argon2id.
//!
//! Hashes are PHC strings (`$argon2id$v=19$m=…,t=…,p=…$<salt>$<hash>`) with a fresh
//! random 16-byte salt. They carry their own parameters, so raising the cost later
//! keeps existing hashes verifiable. Verification compares in constant time (done
//! by the `argon2` crate).

use std::fmt;

use argon2::{Algorithm, Argon2, Params, PasswordHasher as _, PasswordVerifier as _, Version};
use zefir_domain::SecretValue;
use zefir_domain::ports::{CipherError, PasswordHasher};

/// Argon2id password hashing.
///
/// [`Argon2idHasher::new`] uses the OWASP-recommended parameters (19 MiB of memory,
/// 2 iterations, 1 lane); [`Argon2idHasher::with_params`] allows cheaper parameters
/// for tests.
#[derive(Clone)]
pub struct Argon2idHasher {
    params: Params,
}

impl Argon2idHasher {
    /// OWASP minimum memory cost, in KiB (19 MiB).
    pub const MEMORY_KIB: u32 = 19 * 1024;
    /// OWASP iteration count for [`Self::MEMORY_KIB`].
    pub const ITERATIONS: u32 = 2;
    /// Degree of parallelism.
    pub const LANES: u32 = 1;

    /// A hasher with the recommended parameters.
    #[must_use]
    pub fn new() -> Self {
        Self {
            // The recommended parameters are `argon2`'s defaults (and are valid).
            params: Params::DEFAULT,
        }
    }

    /// A hasher with custom parameters (memory in KiB, iterations, lanes). Use
    /// cheap parameters only in tests.
    ///
    /// # Errors
    ///
    /// Returns [`CipherError::Other`] if Argon2 rejects the parameters (for example
    /// less than `8 * lanes` KiB of memory or zero iterations).
    pub fn with_params(memory_kib: u32, iterations: u32, lanes: u32) -> Result<Self, CipherError> {
        let params = Params::new(memory_kib, iterations, lanes, None)
            .map_err(|e| CipherError::Other(format!("invalid argon2 parameters: {e}")))?;
        Ok(Self { params })
    }

    fn argon2(&self) -> Argon2<'static> {
        Argon2::new(Algorithm::Argon2id, Version::V0x13, self.params.clone())
    }
}

impl Default for Argon2idHasher {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for Argon2idHasher {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Argon2idHasher")
            .field("memory_kib", &self.params.m_cost())
            .field("iterations", &self.params.t_cost())
            .field("lanes", &self.params.p_cost())
            .finish()
    }
}

impl PasswordHasher for Argon2idHasher {
    fn hash(&self, password: &SecretValue) -> Result<String, CipherError> {
        self.argon2()
            .hash_password(password.expose())
            .map(|hash| hash.to_string())
            .map_err(|e| CipherError::Other(format!("password hashing failed: {e}")))
    }

    /// Uses the algorithm, version and parameters embedded in `hash`; a malformed
    /// or non-Argon2 hash never matches.
    fn verify(&self, password: &SecretValue, hash: &str) -> bool {
        self.argon2()
            .verify_password(password.expose(), hash)
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cheap() -> Argon2idHasher {
        Argon2idHasher::with_params(8, 1, 1).unwrap()
    }

    #[test]
    fn hash_and_verify_round_trip() {
        let hasher = cheap();
        let password = SecretValue::new("correct horse battery staple");
        let hash = hasher.hash(&password).unwrap();
        assert!(hash.starts_with("$argon2id$v=19$m=8,t=1,p=1$"), "{hash}");
        assert!(hasher.verify(&password, &hash));
    }

    #[test]
    fn wrong_password_does_not_verify() {
        let hasher = cheap();
        let hash = hasher.hash(&SecretValue::new("correct horse")).unwrap();
        assert!(!hasher.verify(&SecretValue::new("correct horsf"), &hash));
        assert!(!hasher.verify(&SecretValue::new(""), &hash));
    }

    #[test]
    fn salts_are_random() {
        let hasher = cheap();
        let password = SecretValue::new("same password");
        assert_ne!(
            hasher.hash(&password).unwrap(),
            hasher.hash(&password).unwrap()
        );
    }

    #[test]
    fn malformed_hashes_never_verify() {
        let hasher = cheap();
        let password = SecretValue::new("whatever password");
        let valid = hasher.hash(&password).unwrap();
        for bad in [
            "",
            "not a hash",
            "$argon2id$",
            "$argon2id$v=19$m=8,t=1,p=1$c2FsdA$",
            "$bcrypt$v=19$m=8,t=1,p=1$c2FsdHNhbHQ$aGFzaA",
            &valid[..valid.len() - 4],
        ] {
            assert!(!hasher.verify(&password, bad), "{bad:?}");
        }
    }

    #[test]
    fn verifies_hashes_made_with_other_parameters() {
        let password = SecretValue::new("a long passphrase");
        let hash = cheap().hash(&password).unwrap();
        let stronger = Argon2idHasher::with_params(16, 2, 1).unwrap();
        assert!(stronger.verify(&password, &hash));
    }

    #[test]
    fn default_uses_owasp_parameters() {
        let params = Argon2idHasher::new().params;
        assert_eq!(params.m_cost(), Argon2idHasher::MEMORY_KIB);
        assert_eq!(params.t_cost(), Argon2idHasher::ITERATIONS);
        assert_eq!(params.p_cost(), Argon2idHasher::LANES);
    }

    #[test]
    fn invalid_parameters_are_rejected() {
        assert!(Argon2idHasher::with_params(8, 0, 1).is_err());
        assert!(Argon2idHasher::with_params(1, 1, 1).is_err());
    }
}
