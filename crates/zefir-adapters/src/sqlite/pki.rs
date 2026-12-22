//! Storage of the fleet's internal CA (`cp.db`: single row of `pki`). The CA
//! key is sealed with the master key, so a backup of `cp.db` plus the master
//! key restores the CA.

use std::sync::Arc;

use thiserror::Error;
use zefir_domain::ports::{CipherError, RepositoryError, SecretCipher};
use zefir_domain::{SealedSecret, SecretValue, Timestamp};
use zeroize::Zeroizing;

use super::SqlitePool;
use super::rows::{get, map_err};
use crate::pki::{CertificateAuthority, PkiError};

/// Associated data of the sealed CA key: a sealed value from another table
/// cannot be swapped in.
const CA_KEY_AAD: &[u8] = b"zefir:pki:ca-key";

/// The CA could not be loaded or created. Never carries key material.
#[derive(Debug, Error)]
pub enum PkiStoreError {
    /// The database failed.
    #[error(transparent)]
    Repository(#[from] RepositoryError),
    /// The sealed key does not open with the master key (wrong key or
    /// tampered row).
    #[error("cannot open the CA key: {0}")]
    Cipher(#[from] CipherError),
    /// The stored or generated CA is unusable.
    #[error(transparent)]
    Pki(#[from] PkiError),
}

/// Loads the fleet's [`CertificateAuthority`] from `cp.db`, generating it on
/// first use.
pub struct SqlitePkiStore {
    pool: SqlitePool,
    cipher: Arc<dyn SecretCipher>,
}

impl std::fmt::Debug for SqlitePkiStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqlitePkiStore").finish_non_exhaustive()
    }
}

impl SqlitePkiStore {
    /// Wraps a pool opened with [`super::Schema::Control`] and the master-key
    /// cipher.
    #[must_use]
    pub fn new(pool: SqlitePool, cipher: Arc<dyn SecretCipher>) -> Self {
        Self { pool, cipher }
    }

    /// The stored CA, or `None` if none was generated yet.
    ///
    /// # Errors
    ///
    /// [`PkiStoreError`] if the database fails, the key does not open with
    /// the master key, or the stored CA is invalid.
    pub async fn load(&self) -> Result<Option<CertificateAuthority>, PkiStoreError> {
        let Some(row) = sqlx::query(
            "SELECT ca_cert_pem, key_id, key_nonce, key_ciphertext FROM pki WHERE id = 1",
        )
        .fetch_optional(&self.pool)
        .await
        .map_err(map_err)?
        else {
            return Ok(None);
        };
        let sealed = SealedSecret {
            key_id: get(&row, "key_id")?,
            nonce: get(&row, "key_nonce")?,
            ciphertext: get(&row, "key_ciphertext")?,
        };
        let certificate_pem: String = get(&row, "ca_cert_pem")?;
        let key = self.cipher.open(&sealed, CA_KEY_AAD)?;
        let key_pem = Zeroizing::new(
            std::str::from_utf8(key.expose())
                .map_err(|_| PkiError::Crypto("the CA key is not PEM".to_owned()))?
                .to_owned(),
        );
        Ok(Some(CertificateAuthority::from_pem(
            &certificate_pem,
            &key_pem,
        )?))
    }

    /// The stored CA; on first use, generates one at `now` and stores it
    /// (certificate in clear, key sealed with the master key).
    ///
    /// Two processes racing on an empty table both generate a CA, but only
    /// the first insert is kept and both return the stored one.
    ///
    /// # Errors
    ///
    /// [`PkiStoreError`] if the database, the cipher or key generation fails.
    pub async fn load_or_create(
        &self,
        now: Timestamp,
    ) -> Result<CertificateAuthority, PkiStoreError> {
        if let Some(ca) = self.load().await? {
            return Ok(ca);
        }
        let ca = CertificateAuthority::generate(now)?;
        let key_pem = ca.key_pem();
        let sealed = self
            .cipher
            .seal(&SecretValue::new(key_pem.as_bytes()), CA_KEY_AAD)?;
        sqlx::query(
            "INSERT INTO pki (id, ca_cert_pem, key_id, key_nonce, key_ciphertext, created_at) \
             VALUES (1, ?, ?, ?, ?, ?) ON CONFLICT (id) DO NOTHING",
        )
        .bind(ca.certificate_pem())
        .bind(&sealed.key_id)
        .bind(&sealed.nonce)
        .bind(&sealed.ciphertext)
        .bind(now.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        self.load().await?.ok_or_else(|| {
            PkiStoreError::Repository(RepositoryError::Corrupt(
                "pki: the CA row vanished after it was written".to_owned(),
            ))
        })
    }
}
