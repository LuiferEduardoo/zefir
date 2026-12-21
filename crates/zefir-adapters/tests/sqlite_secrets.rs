//! Tests for the SQLite secret repository, together with the `XChaCha20-Poly1305` cipher.
#![cfg(all(feature = "sqlite", feature = "crypto"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteProjectRepository, SqliteSecretRepository, SqliteServiceRepository,
};
use zefir_domain::ports::{
    CipherError, ProjectRepository, SecretCipher, SecretRepository, ServiceRepository,
};
use zefir_domain::{
    EnvKey, ImageRef, Project, ProjectId, ProjectName, Secret, SecretId, SecretScope, SecretValue,
    Service, ServiceId, ServiceName, Timestamp,
};

struct Fixture {
    secrets: SqliteSecretRepository,
    services: SqliteServiceRepository,
    project: Project,
    service: Service,
    cipher: XChaChaCipher,
}

async fn fixture() -> Fixture {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let project = Project::new(
        ProjectId::generate(),
        ProjectName::new("shop").unwrap(),
        Timestamp::EPOCH,
    );
    SqliteProjectRepository::new(pool.clone())
        .insert(&project)
        .await
        .unwrap();
    let service = Service::new(
        ServiceId::generate(),
        project.id,
        ServiceName::new("api").unwrap(),
        ImageRef::new("traefik/whoami").unwrap(),
        Timestamp::EPOCH,
    );
    let services = SqliteServiceRepository::new(pool.clone());
    services.insert(&service).await.unwrap();
    Fixture {
        secrets: SqliteSecretRepository::new(pool),
        services,
        project,
        service,
        cipher: XChaChaCipher::new(MasterKey::generate().unwrap()),
    }
}

fn seal(cipher: &XChaChaCipher, scope: SecretScope, key: &str, value: &str, at: i64) -> Secret {
    let key = EnvKey::new(key).unwrap();
    Secret {
        id: SecretId::generate(),
        sealed: cipher
            .seal(&SecretValue::new(value), &scope.associated_data(&key))
            .unwrap(),
        scope,
        key,
        created_at: Timestamp::from_millis(at),
        updated_at: Timestamp::from_millis(at),
    }
}

#[tokio::test]
async fn sealed_secrets_round_trip_and_open() {
    let f = fixture().await;
    let scope = SecretScope::Service(f.service.id);
    let secret = seal(&f.cipher, scope, "DATABASE_URL", "postgres://db", 1);
    f.secrets.upsert(&secret).await.unwrap();

    let key = EnvKey::new("DATABASE_URL").unwrap();
    let stored = f.secrets.get(scope, &key).await.unwrap().unwrap();
    assert_eq!(stored, secret);
    let opened = f
        .cipher
        .open(&stored.sealed, &scope.associated_data(&key))
        .unwrap();
    assert_eq!(opened.expose(), b"postgres://db");
}

#[tokio::test]
async fn upsert_replaces_the_value_and_keeps_identity() {
    let f = fixture().await;
    let scope = SecretScope::Project(f.project.id);
    let first = seal(&f.cipher, scope, "TOKEN", "one", 1);
    f.secrets.upsert(&first).await.unwrap();
    let second = seal(&f.cipher, scope, "TOKEN", "two", 2);
    f.secrets.upsert(&second).await.unwrap();

    let listed = f.secrets.list(scope).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, first.id);
    assert_eq!(listed[0].created_at, first.created_at);
    assert_eq!(listed[0].updated_at, second.updated_at);
    assert_eq!(listed[0].sealed, second.sealed);
}

#[tokio::test]
async fn scopes_are_independent_and_values_cannot_be_swapped() {
    let f = fixture().await;
    let project = SecretScope::Project(f.project.id);
    let service = SecretScope::Service(f.service.id);
    f.secrets
        .upsert(&seal(&f.cipher, project, "TOKEN", "project", 1))
        .await
        .unwrap();
    f.secrets
        .upsert(&seal(&f.cipher, service, "TOKEN", "service", 1))
        .await
        .unwrap();
    assert_eq!(f.secrets.list(project).await.unwrap().len(), 1);
    assert_eq!(f.secrets.list(service).await.unwrap().len(), 1);

    // A ciphertext copied into another scope does not authenticate there.
    let key = EnvKey::new("TOKEN").unwrap();
    let project_secret = f.secrets.get(project, &key).await.unwrap().unwrap();
    assert!(matches!(
        f.cipher
            .open(&project_secret.sealed, &service.associated_data(&key)),
        Err(CipherError::Authentication)
    ));
}

#[tokio::test]
async fn delete_and_cascade() {
    let f = fixture().await;
    let scope = SecretScope::Service(f.service.id);
    let key = EnvKey::new("TOKEN").unwrap();
    f.secrets
        .upsert(&seal(&f.cipher, scope, "TOKEN", "v", 1))
        .await
        .unwrap();
    assert!(f.secrets.delete(scope, &key).await.unwrap());
    assert!(!f.secrets.delete(scope, &key).await.unwrap());

    f.secrets
        .upsert(&seal(&f.cipher, scope, "TOKEN", "v", 1))
        .await
        .unwrap();
    f.services.delete(f.service.id).await.unwrap();
    assert_eq!(f.secrets.list(scope).await.unwrap(), []);
}
