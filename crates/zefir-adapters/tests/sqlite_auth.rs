//! Tests for the API token and webhook repositories.
#![cfg(feature = "sqlite")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteProjectRepository, SqliteServiceRepository,
    SqliteWebhookRepository,
};
use zefir_domain::ports::{
    ApiTokenRepository, ProjectRepository, RepositoryError, ServiceRepository, WebhookRepository,
};
use zefir_domain::{
    ApiToken, ApiTokenId, ImageRef, Project, ProjectId, ProjectName, Scope, SealedSecret, Service,
    ServiceId, ServiceName, Timestamp,
};

#[tokio::test]
async fn tokens_are_found_by_hash_touched_and_revoked() {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let repo = SqliteApiTokenRepository::new(pool);
    let token = ApiToken {
        id: ApiTokenId::generate(),
        name: "ci".into(),
        token_hash: vec![1; 32],
        scopes: BTreeSet::from([Scope::Read, Scope::Deploy]),
        user_id: None,
        created_at: Timestamp::from_millis(1),
        expires_at: Some(Timestamp::from_millis(100)),
        last_used_at: None,
    };
    repo.insert(&token).await.unwrap();
    assert_eq!(
        repo.find_by_hash(&[1; 32]).await.unwrap(),
        Some(token.clone())
    );
    assert_eq!(repo.find_by_hash(&[2; 32]).await.unwrap(), None);

    let duplicate = ApiToken {
        id: ApiTokenId::generate(),
        ..token.clone()
    };
    assert!(matches!(
        repo.insert(&duplicate).await,
        Err(RepositoryError::Conflict(_))
    ));

    repo.touch(token.id, Timestamp::from_millis(5))
        .await
        .unwrap();
    assert_eq!(
        repo.list().await.unwrap()[0].last_used_at,
        Some(Timestamp::from_millis(5))
    );
    assert!(repo.delete(token.id).await.unwrap());
    assert!(!repo.delete(token.id).await.unwrap());
    assert_eq!(repo.list().await.unwrap(), []);
}

#[tokio::test]
async fn webhook_secrets_and_nonces() {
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
        ImageRef::new("acme/api").unwrap(),
        Timestamp::EPOCH,
    );
    let services = SqliteServiceRepository::new(pool.clone());
    services.insert(&service).await.unwrap();
    let repo = SqliteWebhookRepository::new(pool);

    assert_eq!(repo.secret(service.id).await.unwrap(), None);
    let sealed = |byte| SealedSecret {
        key_id: "k".into(),
        nonce: vec![byte; 24],
        ciphertext: vec![byte; 48],
    };
    repo.set_secret(service.id, &sealed(1), Timestamp::from_millis(1))
        .await
        .unwrap();
    repo.set_secret(service.id, &sealed(2), Timestamp::from_millis(2))
        .await
        .unwrap();
    assert_eq!(repo.secret(service.id).await.unwrap(), Some(sealed(2)));

    assert!(
        repo.record_nonce("abc", service.id, Timestamp::from_millis(10))
            .await
            .unwrap()
    );
    assert!(
        !repo
            .record_nonce("abc", service.id, Timestamp::from_millis(11))
            .await
            .unwrap(),
        "a replayed nonce is rejected"
    );
    assert_eq!(
        repo.purge_nonces(Timestamp::from_millis(10)).await.unwrap(),
        0
    );
    assert_eq!(
        repo.purge_nonces(Timestamp::from_millis(11)).await.unwrap(),
        1
    );
    assert!(
        repo.record_nonce("abc", service.id, Timestamp::from_millis(12))
            .await
            .unwrap()
    );

    services.delete(service.id).await.unwrap();
    assert_eq!(repo.secret(service.id).await.unwrap(), None, "cascade");
}
