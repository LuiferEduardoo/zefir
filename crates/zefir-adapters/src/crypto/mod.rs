//! [`SecretCipher`] implemented with XChaCha20-Poly1305.
//!
//! # Envelope
//!
//! Every value is sealed with a fresh, random 24-byte nonce (the extended nonce
//! makes random nonces safe for any realistic number of secrets) under a 32-byte
//! [`MasterKey`]. The associated data passed by the caller (for secrets:
//! [`zefir_domain::SecretScope::associated_data`]) is authenticated but not stored,
//! so a ciphertext moved to another row fails to open.
//!
//! # Key ids and rotation
//!
//! A key's id is derived from the key itself (the first 8 bytes of
//! `SHA-256("zefir-key-id:v1" ‖ key)`, hex-encoded) and stored next to each sealed
//! value. [`XChaChaCipher`] seals with its primary key and opens with any key it
//! knows, so a rotation is: load the new key as primary and the old one as
//! *retired*, re-seal every value, then drop the old key.
//!
//! # Key sources
//!
//! [`MasterKey::load_file`] reads a base64 key from a file that must not be
//! readable by group or others (`0600`), and [`MasterKey::from_env`] from an
//! environment variable. Key material is zeroed on drop and never printed.
//!
//! # Passwords
//!
//! [`Argon2idHasher`] implements [`zefir_domain::ports::PasswordHasher`] with
//! Argon2id PHC strings.

use std::fmt;
use std::io::Write as _;
use std::path::Path;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{Key, XChaCha20Poly1305, XNonce};
use sha2::{Digest, Sha256};
use thiserror::Error;
use zefir_domain::ports::{CipherError, SecretCipher};
use zefir_domain::{SealedSecret, SecretValue};
use zeroize::Zeroizing;

mod password;

pub use password::Argon2idHasher;

/// Length of a master key, in bytes.
pub const KEY_LEN: usize = 32;
/// Length of an XChaCha20-Poly1305 nonce, in bytes.
pub const NONCE_LEN: usize = 24;

/// Failure to load or create a master key. Never carries key material.
#[derive(Debug, Error)]
pub enum KeyError {
    /// The key is not base64 or not 32 bytes long.
    #[error("master key must be {KEY_LEN} bytes encoded as base64")]
    Malformed,
    /// The key file is readable by group or others.
    #[error(
        "master key file `{path}` has mode {mode:o}; it must not be accessible by group or others (use 0600)"
    )]
    InsecurePermissions {
        /// The file.
        path: String,
        /// Its permission bits.
        mode: u32,
    },
    /// Reading or writing the key file failed.
    #[error("master key file `{path}`: {source}")]
    Io {
        /// The file.
        path: String,
        /// The underlying error.
        #[source]
        source: std::io::Error,
    },
    /// The operating system's random number generator failed.
    #[error("random number generator failure: {0}")]
    Random(String),
}

/// A 32-byte master key. Zeroed on drop; `Debug` prints the id only.
#[derive(Clone)]
pub struct MasterKey {
    id: String,
    bytes: Zeroizing<[u8; KEY_LEN]>,
}

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MasterKey")
            .field("id", &self.id)
            .finish_non_exhaustive()
    }
}

impl MasterKey {
    /// Wraps raw key bytes.
    #[must_use]
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        let bytes = Zeroizing::new(bytes);
        let digest = Sha256::new()
            .chain_update(b"zefir-key-id:v1")
            .chain_update(bytes.as_slice())
            .finalize();
        Self {
            id: hex::encode(&digest[..8]),
            bytes,
        }
    }

    /// Generates a random key.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError::Random`] if the OS random number generator fails.
    pub fn generate() -> Result<Self, KeyError> {
        let mut bytes = Zeroizing::new([0u8; KEY_LEN]);
        getrandom::fill(bytes.as_mut_slice()).map_err(|e| KeyError::Random(e.to_string()))?;
        Ok(Self::from_bytes(*bytes))
    }

    /// Decodes a base64 (standard alphabet, padded) key. Surrounding whitespace is
    /// ignored.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError::Malformed`] unless the input decodes to exactly 32 bytes.
    pub fn from_base64(encoded: &str) -> Result<Self, KeyError> {
        let decoded = Zeroizing::new(
            BASE64
                .decode(encoded.trim())
                .map_err(|_| KeyError::Malformed)?,
        );
        let bytes: [u8; KEY_LEN] = decoded
            .as_slice()
            .try_into()
            .map_err(|_| KeyError::Malformed)?;
        Ok(Self::from_bytes(bytes))
    }

    /// Reads a base64 key from the environment variable `var`; `Ok(None)` if unset.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError::Malformed`] if the variable is set but invalid.
    pub fn from_env(var: &str) -> Result<Option<Self>, KeyError> {
        match std::env::var(var) {
            Ok(value) => Self::from_base64(&Zeroizing::new(value)).map(Some),
            Err(_) => Ok(None),
        }
    }

    /// Reads a base64 key from a file. On Unix the file must not grant any
    /// permission to group or others.
    ///
    /// # Errors
    ///
    /// Returns a [`KeyError`] if the file cannot be read, is too permissive, or
    /// does not hold a valid key.
    pub fn load_file(path: &Path) -> Result<Self, KeyError> {
        let io = |source| KeyError::Io {
            path: path.display().to_string(),
            source,
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(path).map_err(io)?.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                return Err(KeyError::InsecurePermissions {
                    path: path.display().to_string(),
                    mode,
                });
            }
        }
        let contents = Zeroizing::new(std::fs::read_to_string(path).map_err(io)?);
        Self::from_base64(&contents)
    }

    /// Writes the key, base64-encoded, to a new file created with mode `0600`.
    /// Refuses to overwrite an existing file.
    ///
    /// # Errors
    ///
    /// Returns [`KeyError::Io`] if the file exists or cannot be written.
    pub fn write_new_file(&self, path: &Path) -> Result<(), KeyError> {
        let io = |source| KeyError::Io {
            path: path.display().to_string(),
            source,
        };
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(path).map_err(io)?;
        file.write_all(self.to_base64().as_bytes()).map_err(io)?;
        file.write_all(b"\n").map_err(io)?;
        file.sync_all().map_err(io)
    }

    /// The key id stored next to every value sealed with this key.
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }

    /// The base64 encoding of the key. Handle with care.
    #[must_use]
    pub fn to_base64(&self) -> Zeroizing<String> {
        Zeroizing::new(BASE64.encode(self.bytes.as_slice()))
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(&Key::from(*self.bytes))
    }
}

/// Seals with a primary [`MasterKey`]; opens with the primary or any retired key.
#[derive(Debug, Clone)]
pub struct XChaChaCipher {
    primary: MasterKey,
    retired: Vec<MasterKey>,
}

impl XChaChaCipher {
    /// A cipher with a single key.
    #[must_use]
    pub fn new(primary: MasterKey) -> Self {
        Self {
            primary,
            retired: Vec::new(),
        }
    }

    /// Adds a key that can still open old values but is never used to seal.
    #[must_use]
    pub fn with_retired_key(mut self, key: MasterKey) -> Self {
        self.retired.push(key);
        self
    }

    /// The id of the key used for sealing.
    #[must_use]
    pub fn primary_key_id(&self) -> &str {
        self.primary.id()
    }

    fn key(&self, id: &str) -> Option<&MasterKey> {
        std::iter::once(&self.primary)
            .chain(&self.retired)
            .find(|k| k.id() == id)
    }
}

impl SecretCipher for XChaChaCipher {
    fn seal(
        &self,
        plaintext: &SecretValue,
        associated_data: &[u8],
    ) -> Result<SealedSecret, CipherError> {
        let mut nonce = [0u8; NONCE_LEN];
        getrandom::fill(&mut nonce).map_err(|e| CipherError::Other(e.to_string()))?;
        let ciphertext = self
            .primary
            .cipher()
            .encrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: plaintext.expose(),
                    aad: associated_data,
                },
            )
            .map_err(|_| CipherError::Other("encryption failed".to_owned()))?;
        Ok(SealedSecret {
            key_id: self.primary.id().to_owned(),
            nonce: nonce.to_vec(),
            ciphertext,
        })
    }

    fn open(
        &self,
        sealed: &SealedSecret,
        associated_data: &[u8],
    ) -> Result<SecretValue, CipherError> {
        let key = self.key(&sealed.key_id).ok_or_else(|| {
            CipherError::Other(format!("unknown master key id `{}`", sealed.key_id))
        })?;
        let nonce: [u8; NONCE_LEN] = sealed
            .nonce
            .as_slice()
            .try_into()
            .map_err(|_| CipherError::Authentication)?;
        let plaintext = key
            .cipher()
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &sealed.ciphertext,
                    aad: associated_data,
                },
            )
            .map_err(|_| CipherError::Authentication)?;
        Ok(SecretValue::new(plaintext))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cipher() -> XChaChaCipher {
        XChaChaCipher::new(MasterKey::generate().unwrap())
    }

    #[test]
    fn round_trips() {
        let cipher = cipher();
        let sealed = cipher
            .seal(&SecretValue::new("postgres://u:p@db/app"), b"aad")
            .unwrap();
        assert_eq!(sealed.nonce.len(), NONCE_LEN);
        assert_eq!(sealed.key_id, cipher.primary_key_id());
        let opened = cipher.open(&sealed, b"aad").unwrap();
        assert_eq!(opened.expose(), b"postgres://u:p@db/app");
    }

    #[test]
    fn nonces_are_unique_per_seal() {
        let cipher = cipher();
        let value = SecretValue::new("same");
        let a = cipher.seal(&value, b"aad").unwrap();
        let b = cipher.seal(&value, b"aad").unwrap();
        assert_ne!(a.nonce, b.nonce);
        assert_ne!(a.ciphertext, b.ciphertext);
    }

    #[test]
    fn detects_tampering() {
        let cipher = cipher();
        let sealed = cipher.seal(&SecretValue::new("value"), b"aad").unwrap();

        let mut flipped = sealed.clone();
        flipped.ciphertext[0] ^= 1;
        assert!(matches!(
            cipher.open(&flipped, b"aad"),
            Err(CipherError::Authentication)
        ));

        let mut nonce = sealed.clone();
        nonce.nonce[0] ^= 1;
        assert!(matches!(
            cipher.open(&nonce, b"aad"),
            Err(CipherError::Authentication)
        ));

        let mut truncated = sealed;
        truncated.nonce.pop();
        assert!(matches!(
            cipher.open(&truncated, b"aad"),
            Err(CipherError::Authentication)
        ));
    }

    #[test]
    fn rejects_wrong_associated_data() {
        let cipher = cipher();
        let sealed = cipher
            .seal(&SecretValue::new("value"), b"service/a:TOKEN")
            .unwrap();
        assert!(matches!(
            cipher.open(&sealed, b"service/b:TOKEN"),
            Err(CipherError::Authentication)
        ));
    }

    #[test]
    fn rejects_wrong_key() {
        let sealed = cipher().seal(&SecretValue::new("value"), b"aad").unwrap();
        let other = cipher();
        assert!(matches!(
            other.open(&sealed, b"aad"),
            Err(CipherError::Other(_))
        ));
        // Same id, different key material: authentication fails.
        let mut forged = sealed;
        forged.key_id = other.primary_key_id().to_owned();
        assert!(matches!(
            other.open(&forged, b"aad"),
            Err(CipherError::Authentication)
        ));
    }

    #[test]
    fn retired_keys_open_but_never_seal() {
        let old = MasterKey::generate().unwrap();
        let sealed = XChaChaCipher::new(old.clone())
            .seal(&SecretValue::new("value"), b"aad")
            .unwrap();
        let rotated = XChaChaCipher::new(MasterKey::generate().unwrap()).with_retired_key(old);
        assert_eq!(rotated.open(&sealed, b"aad").unwrap().expose(), b"value");
        let resealed = rotated.seal(&SecretValue::new("value"), b"aad").unwrap();
        assert_eq!(resealed.key_id, rotated.primary_key_id());
    }

    #[test]
    fn key_ids_are_stable_and_keys_never_printed() {
        let key = MasterKey::from_bytes([7; KEY_LEN]);
        let again = MasterKey::from_base64(&key.to_base64()).unwrap();
        assert_eq!(key.id(), again.id());
        assert_eq!(key.id().len(), 16);
        let debug = format!("{key:?}");
        assert!(debug.contains(key.id()));
        assert!(!debug.contains(key.to_base64().as_str()));
    }

    #[test]
    fn rejects_malformed_keys() {
        assert!(matches!(
            MasterKey::from_base64("not base64!"),
            Err(KeyError::Malformed)
        ));
        assert!(matches!(
            MasterKey::from_base64(&BASE64.encode([1u8; 16])),
            Err(KeyError::Malformed)
        ));
    }

    #[cfg(unix)]
    #[test]
    fn key_files_must_be_private() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("master.key");
        let key = MasterKey::generate().unwrap();
        key.write_new_file(&path).unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(MasterKey::load_file(&path).unwrap().id(), key.id());
        assert!(key.write_new_file(&path).is_err(), "never overwrites");

        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(matches!(
            MasterKey::load_file(&path),
            Err(KeyError::InsecurePermissions { mode: 0o644, .. })
        ));
    }
}
