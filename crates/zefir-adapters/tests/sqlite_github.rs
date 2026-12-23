//! Tests for the GitHub App, Git source and build repositories (plan 0009).
#![cfg(all(feature = "sqlite", feature = "crypto"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;

use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteBuildRepository, SqliteGitSourceRepository, SqliteGithubRepository,
    SqliteProjectRepository, SqliteServiceRepository,
};
use zefir_domain::ports::{
    BuildRepository, GitSourceRepository, GithubRepository, ProjectRepository, SecretCipher,
    ServiceRepository,
};
use zefir_domain::{
    AppSecretKind, BranchName, Build, BuildStatus, BuildTrigger, CommitInfo, CommitSha, EnvKey,
    GitSource, GithubApp, GithubAppId, GithubInstallation, GithubState, ImageRef, Project,
    ProjectId, ProjectName, RepoPath, RepositoryName, SecretValue, Service, ServiceId, ServiceName,
    SessionId, StatePurpose, Timestamp, UserId,
};

const PEM: &str = "-----BEGIN RSA PRIVATE KEY-----\ncanary-key\n-----END RSA PRIVATE KEY-----";

struct Fixture {
    pool: sqlx::SqlitePool,
    github: SqliteGithubRepository,
    sources: SqliteGitSourceRepository,
    builds: SqliteBuildRepository,
    cipher: XChaChaCipher,
    services: Vec<ServiceId>,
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
    let repo = SqliteServiceRepository::new(pool.clone());
    let mut services = Vec::new();
    for name in ["api", "web"] {
        let service = Service::new(
            ServiceId::generate(),
            project.id,
            ServiceName::new(name).unwrap(),
            ImageRef::new("zefir-build/shop/api").unwrap(),
            Timestamp::EPOCH,
        );
        repo.insert(&service).await.unwrap();
        services.push(service.id);
    }
    Fixture {
        github: SqliteGithubRepository::new(pool.clone()),
        sources: SqliteGitSourceRepository::new(pool.clone()),
        builds: SqliteBuildRepository::new(pool.clone()),
        cipher: XChaChaCipher::new(MasterKey::generate().unwrap()),
        pool,
        services,
    }
}

fn app(cipher: &XChaChaCipher, app_id: u64) -> GithubApp {
    let id = GithubAppId::generate();
    let seal = |value: &str, kind| {
        cipher
            .seal(
                &SecretValue::new(value),
                &GithubApp::associated_data(id, kind),
            )
            .unwrap()
    };
    GithubApp {
        id,
        app_id,
        slug: "zefir-example".into(),
        name: "Zefir example".into(),
        owner: "acme".into(),
        html_url: "https://github.com/apps/zefir-example".into(),
        client_id: "Iv1.abc".into(),
        private_key: seal(PEM, AppSecretKind::PrivateKey),
        webhook_secret: seal("whsec", AppSecretKind::WebhookSecret),
        client_secret: seal("csec", AppSecretKind::ClientSecret),
        created_at: Timestamp::from_millis(1),
    }
}

fn source(app: GithubAppId, repository_id: u64) -> GitSource {
    GitSource {
        app_id: app,
        installation_id: 99,
        repository: RepositoryName::new("acme/web").unwrap(),
        repository_id,
        branch: BranchName::new("main").unwrap(),
        dockerfile: RepoPath::new("apps/web/Dockerfile").unwrap(),
        context: RepoPath::new("apps/web").unwrap(),
        build_args: BTreeMap::from([(EnvKey::new("NODE_ENV").unwrap(), "production".into())]),
        build_secrets: vec![EnvKey::new("NPM_TOKEN").unwrap()],
        auto_deploy: true,
    }
}

#[tokio::test]
async fn apps_round_trip_sealed_and_open_only_with_their_own_associated_data() {
    let f = fixture().await;
    let stored = app(&f.cipher, 123);
    f.github.insert_app(&stored).await.unwrap();

    assert_eq!(
        f.github.get_app(stored.id).await.unwrap(),
        Some(stored.clone())
    );
    assert_eq!(f.github.find_app(123).await.unwrap(), Some(stored.clone()));
    assert_eq!(f.github.find_app(124).await.unwrap(), None);
    assert_eq!(
        f.github.list_apps().await.unwrap(),
        std::slice::from_ref(&stored)
    );
    let opened = f
        .cipher
        .open(
            &stored.private_key,
            &GithubApp::associated_data(stored.id, AppSecretKind::PrivateKey),
        )
        .unwrap();
    assert_eq!(opened.expose(), PEM.as_bytes());
    // The webhook secret does not open as the private key.
    assert!(
        f.cipher
            .open(
                &stored.webhook_secret,
                &GithubApp::associated_data(stored.id, AppSecretKind::PrivateKey),
            )
            .is_err()
    );
    // Nothing in the table is the plaintext.
    let raw: Vec<u8> = sqlx::query_scalar("SELECT key_ciphertext FROM github_apps")
        .fetch_one(&f.pool)
        .await
        .unwrap();
    assert!(!raw.windows(10).any(|w| w == b"canary-key"));
    // GitHub app ids are unique.
    assert!(f.github.insert_app(&app(&f.cipher, 123)).await.is_err());
}

#[tokio::test]
async fn installations_are_upserted_and_deleted_with_their_app() {
    let f = fixture().await;
    let stored = app(&f.cipher, 1);
    f.github.insert_app(&stored).await.unwrap();
    let mut installation = GithubInstallation {
        id: 99,
        app_id: stored.id,
        account: "acme".into(),
        account_type: "Organization".into(),
        repository_selection: "selected".into(),
        suspended: false,
        created_at: Timestamp::from_millis(5),
        updated_at: Timestamp::from_millis(5),
    };
    f.github.upsert_installation(&installation).await.unwrap();
    installation.suspended = true;
    installation.updated_at = Timestamp::from_millis(9);
    let mut update = installation.clone();
    update.created_at = Timestamp::from_millis(9);
    f.github.upsert_installation(&update).await.unwrap();
    // The creation time is kept.
    assert_eq!(
        f.github.get_installation(99).await.unwrap(),
        Some(installation.clone())
    );
    assert_eq!(
        f.github.list_installations(stored.id).await.unwrap(),
        [installation]
    );
    assert!(f.github.delete_app(stored.id).await.unwrap());
    assert_eq!(f.github.get_installation(99).await.unwrap(), None);
    assert!(!f.github.delete_installation(99).await.unwrap());
}

#[tokio::test]
async fn states_are_single_use_and_deliveries_are_recorded_once() {
    let f = fixture().await;
    let state = GithubState {
        hash: vec![7; 32],
        purpose: StatePurpose::Install,
        session_id: SessionId::generate(),
        user_id: UserId::generate(),
        app_id: Some(GithubAppId::generate()),
        organization: Some("acme".into()),
        expires_at: Timestamp::from_millis(100),
    };
    f.github.insert_state(&state).await.unwrap();
    assert_eq!(
        f.github.take_state(&state.hash).await.unwrap(),
        Some(state.clone())
    );
    assert_eq!(f.github.take_state(&state.hash).await.unwrap(), None);

    assert!(
        f.github
            .record_delivery("d-1", Timestamp::from_millis(10))
            .await
            .unwrap()
    );
    assert!(
        !f.github
            .record_delivery("d-1", Timestamp::from_millis(11))
            .await
            .unwrap()
    );
    f.github.forget_delivery("d-1").await.unwrap();
    assert!(
        f.github
            .record_delivery("d-1", Timestamp::from_millis(12))
            .await
            .unwrap()
    );
    f.github.insert_state(&state).await.unwrap();
    // The delivery is older than the cut-off and the state has expired.
    let purged = f
        .github
        .purge(Timestamp::from_millis(13), Timestamp::from_millis(100))
        .await
        .unwrap();
    assert_eq!(purged, 2);
}

#[tokio::test]
async fn git_sources_round_trip_and_are_found_by_repository() {
    let f = fixture().await;
    let stored = app(&f.cipher, 1);
    f.github.insert_app(&stored).await.unwrap();
    let (api, web) = (f.services[0], f.services[1]);
    assert_eq!(f.sources.get(api).await.unwrap(), None);
    f.sources.set(api, &source(stored.id, 42)).await.unwrap();
    f.sources.set(web, &source(stored.id, 43)).await.unwrap();
    let mut changed = source(stored.id, 42);
    changed.branch = BranchName::new("release/1").unwrap();
    changed.auto_deploy = false;
    changed.build_args.clear();
    f.sources.set(web, &changed).await.unwrap();

    assert_eq!(
        f.sources.get(api).await.unwrap(),
        Some(source(stored.id, 42))
    );
    let mut by_repo = f.sources.list_by_repository(42).await.unwrap();
    by_repo.sort_by_key(|(id, _)| *id);
    let mut expected = vec![(api, source(stored.id, 42)), (web, changed)];
    expected.sort_by_key(|(id, _)| *id);
    assert_eq!(by_repo, expected);
    assert!(f.sources.uses_app(stored.id).await.unwrap());
    // An app used by a service cannot be deleted.
    assert!(f.github.delete_app(stored.id).await.is_err());
    assert!(f.sources.delete(api).await.unwrap());
    assert!(!f.sources.delete(api).await.unwrap());
}

#[tokio::test]
async fn builds_and_their_logs_round_trip() {
    let f = fixture().await;
    let service = f.services[0];
    let commit = CommitInfo::new(
        CommitSha::new("0123456789abcdef0123456789abcdef01234567").unwrap(),
        Some("feat: x"),
        Some("Ada"),
    );
    let mut first = Build::queued(
        service,
        None,
        BuildTrigger::Push,
        commit.clone(),
        BranchName::new("main").unwrap(),
        true,
        Timestamp::from_millis(1),
    );
    f.builds.insert(&first).await.unwrap();
    let second = Build::queued(
        service,
        None,
        BuildTrigger::Manual,
        commit,
        BranchName::new("main").unwrap(),
        false,
        Timestamp::from_millis(2),
    );
    f.builds.insert(&second).await.unwrap();
    assert_eq!(
        f.builds.list_unfinished().await.unwrap(),
        [first.clone(), second.clone()]
    );

    first
        .transition(BuildStatus::Fetching, Timestamp::from_millis(3), None)
        .unwrap();
    first
        .transition(BuildStatus::Building, Timestamp::from_millis(4), None)
        .unwrap();
    first.image = Some(ImageRef::new("zefir-build/shop/api:0123456789ab").unwrap());
    first.image_id = Some(ImageRef::image_id(&format!("sha256:{}", "e".repeat(64))).unwrap());
    first
        .transition(BuildStatus::Succeeded, Timestamp::from_millis(5), None)
        .unwrap();
    f.builds.update(&first).await.unwrap();

    assert_eq!(f.builds.get(first.id).await.unwrap(), Some(first.clone()));
    assert_eq!(
        f.builds.list_by_service(service, 10).await.unwrap(),
        [second.clone(), first.clone()]
    );
    assert_eq!(
        f.builds.list_recent(1).await.unwrap(),
        std::slice::from_ref(&second)
    );
    assert_eq!(f.builds.list_unfinished().await.unwrap(), [second]);

    assert_eq!(f.builds.log(first.id).await.unwrap(), "");
    f.builds.set_log(first.id, "#1 FROM\n#2 RUN").await.unwrap();
    f.builds.set_log(first.id, "#2 RUN\n#3 done").await.unwrap();
    assert_eq!(f.builds.log(first.id).await.unwrap(), "#2 RUN\n#3 done");
}
