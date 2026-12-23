//! Tests for the SQLite registry credential repository, together with the
//! `XChaCha20-Poly1305` cipher.
#![cfg(all(feature = "sqlite", feature = "crypto"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{self, Schema, SqlitePool, SqliteRegistryCredentialRepository};
use zefir_domain::ports::{CipherError, RegistryCredentialRepository, SecretCipher};
use zefir_domain::{
    RegistryCredential, RegistryCredentialId, RegistryHost, SecretValue, Timestamp,
};

/// One stored row: host, username, key id, nonce, ciphertext.
type Row = (String, String, String, Vec<u8>, Vec<u8>);

const TOKEN: &str = "ghp_registry-token-that-must-not-leak";

async fn fixture() -> (
    SqlitePool,
    SqliteRegistryCredentialRepository,
    XChaChaCipher,
) {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let repo = SqliteRegistryCredentialRepository::new(pool.clone());
    (
        pool,
        repo,
        XChaChaCipher::new(MasterKey::generate().unwrap()),
    )
}

fn seal(
    cipher: &XChaChaCipher,
    host: &str,
    username: &str,
    password: &str,
    at: i64,
) -> RegistryCredential {
    let host = RegistryHost::new(host).unwrap();
    RegistryCredential {
        id: RegistryCredentialId::generate(),
        sealed: cipher
            .seal(
                &SecretValue::new(password),
                &RegistryCredential::associated_data(&host, username),
            )
            .unwrap(),
        host,
        username: username.to_owned(),
        created_at: Timestamp::from_millis(at),
        updated_at: Timestamp::from_millis(at),
    }
}

#[tokio::test]
async fn credentials_round_trip_and_open() {
    let (_pool, repo, cipher) = fixture().await;
    let stored = seal(&cipher, "ghcr.io", "acme-bot", TOKEN, 1_000);
    repo.upsert(&stored).await.unwrap();

    let ghcr = RegistryHost::new("ghcr.io").unwrap();
    let loaded = repo.get(&ghcr).await.unwrap().unwrap();
    assert_eq!(loaded, stored);
    let opened = cipher
        .open(
            &loaded.sealed,
            &RegistryCredential::associated_data(&ghcr, "acme-bot"),
        )
        .unwrap();
    assert_eq!(opened.expose(), TOKEN.as_bytes());
    assert!(
        repo.get(&RegistryHost::docker_hub())
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn the_password_is_not_stored_in_plaintext() {
    let (pool, repo, cipher) = fixture().await;
    repo.upsert(&seal(&cipher, "ghcr.io", "acme-bot", TOKEN, 1_000))
        .await
        .unwrap();
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT host, username, key_id, nonce, ciphertext FROM registry_credentials",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(rows.len(), 1);
    let (host, username, key_id, nonce, ciphertext) = &rows[0];
    assert_eq!((host.as_str(), username.as_str()), ("ghcr.io", "acme-bot"));
    assert_ne!(key_id.as_str(), "");
    assert_eq!(nonce.len(), 24);
    let needle = TOKEN.as_bytes();
    for column in [nonce.as_slice(), ciphertext.as_slice(), key_id.as_bytes()] {
        assert!(!column.windows(needle.len()).any(|w| w == needle));
    }
    // Nothing in the whole row holds the token either.
    let dump: String = sqlx::query_scalar(
        "SELECT id || host || username || key_id || hex(nonce) || hex(ciphertext) FROM registry_credentials",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(!dump.contains(TOKEN));
}

#[tokio::test]
async fn a_ciphertext_does_not_open_for_another_host_or_username() {
    let (_pool, repo, cipher) = fixture().await;
    repo.upsert(&seal(&cipher, "ghcr.io", "acme-bot", TOKEN, 1_000))
        .await
        .unwrap();
    let loaded = repo
        .get(&RegistryHost::new("ghcr.io").unwrap())
        .await
        .unwrap()
        .unwrap();
    for (host, username) in [("docker.io", "acme-bot"), ("ghcr.io", "someone-else")] {
        let err = cipher
            .open(
                &loaded.sealed,
                &RegistryCredential::associated_data(&RegistryHost::new(host).unwrap(), username),
            )
            .unwrap_err();
        assert!(matches!(err, CipherError::Authentication));
    }
}

#[tokio::test]
async fn replacing_keeps_the_id_and_creation_time() {
    let (_pool, repo, cipher) = fixture().await;
    let first = seal(&cipher, "ghcr.io", "acme-bot", TOKEN, 1_000);
    repo.upsert(&first).await.unwrap();
    let second = seal(&cipher, "ghcr.io", "new-bot", "ghp_rotated", 2_000);
    repo.upsert(&second).await.unwrap();

    let ghcr = RegistryHost::new("ghcr.io").unwrap();
    let loaded = repo.get(&ghcr).await.unwrap().unwrap();
    assert_eq!(loaded.id, first.id);
    assert_eq!(loaded.created_at, Timestamp::from_millis(1_000));
    assert_eq!(loaded.updated_at, Timestamp::from_millis(2_000));
    assert_eq!(loaded.username, "new-bot");
    let opened = cipher
        .open(
            &loaded.sealed,
            &RegistryCredential::associated_data(&ghcr, "new-bot"),
        )
        .unwrap();
    assert_eq!(opened.expose(), b"ghp_rotated");
    assert_eq!(repo.list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn list_is_ordered_by_host_and_delete_reports_misses() {
    let (_pool, repo, cipher) = fixture().await;
    for host in ["registry.example.com:5000", "docker.io", "ghcr.io"] {
        repo.upsert(&seal(&cipher, host, "bot", TOKEN, 1_000))
            .await
            .unwrap();
    }
    let hosts: Vec<String> = repo
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.host.to_string())
        .collect();
    assert_eq!(hosts, ["docker.io", "ghcr.io", "registry.example.com:5000"]);

    let ghcr = RegistryHost::new("ghcr.io").unwrap();
    assert!(repo.delete(&ghcr).await.unwrap());
    assert!(!repo.delete(&ghcr).await.unwrap());
    assert!(repo.get(&ghcr).await.unwrap().is_none());
    assert_eq!(repo.list().await.unwrap().len(), 2);
}
