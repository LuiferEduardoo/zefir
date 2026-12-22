//! Tests for the storage of the fleet's internal CA (`cp.db`: `pki`): generated
//! once, reloaded afterwards, its key sealed with the master key.
#![cfg(all(feature = "sqlite", feature = "pki", feature = "crypto"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;

use sqlx::Row as _;
use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{self, PkiStoreError, Schema, SqlitePkiStore, SqlitePool};
use zefir_domain::Timestamp;
use zefir_domain::ports::CipherError;

const NOW: Timestamp = Timestamp::from_millis(1_767_225_600_000);

fn cipher(key: &MasterKey) -> Arc<XChaChaCipher> {
    Arc::new(XChaChaCipher::new(key.clone()))
}

async fn pool() -> SqlitePool {
    sqlite::open_in_memory(Schema::Control).await.unwrap()
}

#[tokio::test]
async fn the_ca_is_generated_once_and_reloaded() {
    let pool = pool().await;
    let key = MasterKey::generate().unwrap();
    let store = SqlitePkiStore::new(pool.clone(), cipher(&key));
    assert!(store.load().await.unwrap().is_none());

    let ca = store.load_or_create(NOW).await.unwrap();
    let again = store
        .load_or_create(Timestamp::from_millis(NOW.as_millis() + 60_000))
        .await
        .unwrap();
    assert_eq!(again.fingerprint(), ca.fingerprint());
    assert_eq!(*again.key_pem(), *ca.key_pem());
    assert_eq!(again.validity(), ca.validity(), "not regenerated");

    // Another process with the same master key loads the same CA.
    let other = SqlitePkiStore::new(pool, cipher(&key));
    assert_eq!(
        other.load().await.unwrap().unwrap().fingerprint(),
        ca.fingerprint()
    );
}

#[tokio::test]
async fn the_ca_key_is_sealed_at_rest() {
    let pool = pool().await;
    let key = MasterKey::generate().unwrap();
    let ca = SqlitePkiStore::new(pool.clone(), cipher(&key))
        .load_or_create(NOW)
        .await
        .unwrap();

    let row = sqlx::query("SELECT * FROM pki")
        .fetch_one(&pool)
        .await
        .unwrap();
    let ciphertext: Vec<u8> = row.get("key_ciphertext");
    let key_pem = ca.key_pem();
    assert!(
        !ciphertext
            .windows(b"PRIVATE KEY".len())
            .any(|w| w == b"PRIVATE KEY")
    );
    let body = key_pem.lines().nth(1).unwrap();
    for column in ["ca_cert_pem", "key_id"] {
        let value: String = row.get(column);
        assert!(!value.contains(body), "{column} holds the key");
    }
    assert_eq!(row.get::<String, _>("key_id"), key.id());
    assert_eq!(row.get::<String, _>("ca_cert_pem"), ca.certificate_pem());
    assert_eq!(row.get::<i64, _>("created_at"), NOW.as_millis());
}

#[tokio::test]
async fn another_master_key_cannot_open_the_ca() {
    let pool = pool().await;
    SqlitePkiStore::new(pool.clone(), cipher(&MasterKey::generate().unwrap()))
        .load_or_create(NOW)
        .await
        .unwrap();

    let wrong = SqlitePkiStore::new(pool, cipher(&MasterKey::generate().unwrap()));
    let err = wrong.load().await.unwrap_err();
    // Another key id: the cipher does not know the key that sealed it.
    assert!(matches!(err, PkiStoreError::Cipher(_)), "{err}");
    assert!(
        wrong.load_or_create(NOW).await.is_err(),
        "never replaced by a new CA"
    );
}

#[tokio::test]
async fn a_tampered_ca_key_does_not_open() {
    let pool = pool().await;
    let key = MasterKey::generate().unwrap();
    let store = SqlitePkiStore::new(pool.clone(), cipher(&key));
    store.load_or_create(NOW).await.unwrap();
    sqlx::query("UPDATE pki SET key_ciphertext = zeroblob(length(key_ciphertext))")
        .execute(&pool)
        .await
        .unwrap();
    let err = store.load().await.unwrap_err();
    assert!(
        matches!(err, PkiStoreError::Cipher(CipherError::Authentication)),
        "{err}"
    );
}

#[tokio::test]
async fn the_ca_row_is_single() {
    let pool = pool().await;
    let err = sqlx::query(
        "INSERT INTO pki (id, ca_cert_pem, key_id, key_nonce, key_ciphertext, created_at) \
         VALUES (2, '', '', x'00', x'00', 0)",
    )
    .execute(&pool)
    .await
    .unwrap_err();
    assert!(err.to_string().contains("CHECK"), "{err}");
}
