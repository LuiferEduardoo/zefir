//! The self-update through the HTTP API and the scheduler: status, checks
//! against a fake release feed, settings, applying (the request file), the
//! automatic window with a manual clock, and the updater's status file.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt as _;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository, SqliteDeploymentRepository,
    SqliteDomainRepository, SqliteNodeRepository, SqlitePool, SqliteProjectRepository,
    SqliteRegistryCredentialRepository, SqliteReleaseRepository, SqliteSecretRepository,
    SqliteServiceRepository, SqliteSessionRepository, SqliteUpdateRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_adapters::update::encode_run;
use zefir_control::app::{
    ControlOptions, ControlPlane, NewToken, Repositories, UpdateFiles, UpdatePorts,
};
use zefir_control::http::router;
use zefir_domain::ports::{
    DeploymentRepository as _, FeedError, ManualClock, ReleaseFeed, ReleaseRepository as _,
};
use zefir_domain::update::{ReleaseInfo, UpdatePhase, UpdateRun, Version};
use zefir_domain::{
    DeployTrigger, Deployment, DeploymentId, DeploymentStatus, ImageRef, Release, ReleaseId, Scope,
    ServiceId, Timestamp,
};

/// 08:00 UTC.
const NOW: i64 = 1_800_000_000_000;

/// A release feed answering whatever the test sets.
struct FakeFeed(Mutex<Result<ReleaseInfo, FeedError>>);

#[async_trait]
impl ReleaseFeed for FakeFeed {
    async fn latest(&self) -> Result<ReleaseInfo, FeedError> {
        self.0.lock().unwrap().clone()
    }
}

fn release(version: &str) -> ReleaseInfo {
    ReleaseInfo {
        version: Version::parse(version).unwrap(),
        name: format!("Zefir {version}"),
        notes: "## Changes\n- <script>alert(1)</script> self-update".into(),
        url: format!("https://github.com/LuiferEduardoo/zefir/releases/tag/v{version}"),
        published_at: "2027-01-05T10:00:00Z".into(),
        installable: true,
    }
}

struct Harness {
    app: Arc<ControlPlane>,
    router: Router,
    clock: Arc<ManualClock>,
    feed: Arc<FakeFeed>,
    pool: SqlitePool,
    dir: TempDir,
    admin: String,
    reader: String,
}

impl Harness {
    async fn new() -> Self {
        let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
        let repos = Repositories {
            projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
            services: Arc::new(SqliteServiceRepository::new(pool.clone())),
            domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
            secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
            registries: Arc::new(SqliteRegistryCredentialRepository::new(pool.clone())),
            releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
            deployments: Arc::new(SqliteDeploymentRepository::new(pool.clone())),
            tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
            webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
            users: Arc::new(SqliteUserRepository::new(pool.clone())),
            sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
            audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
            nodes: Arc::new(SqliteNodeRepository::new(pool.clone())),
        };
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("update")).unwrap();
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
        let feed = Arc::new(FakeFeed(Mutex::new(Err(FeedError::NoRelease))));
        let app = Arc::new(
            ControlPlane::new(
                repos,
                Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
                Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
                clock.clone(),
                ControlOptions::default(),
            )
            .with_updates(UpdatePorts {
                repository: Arc::new(SqliteUpdateRepository::new(pool.clone())),
                feed: Some(feed.clone()),
                files: UpdateFiles {
                    request: dir.path().join("update/request"),
                    status: dir.path().join("status.json"),
                    trigger: dir.path().join("zefir-updater.path"),
                },
                current: Version::parse("0.2.0").unwrap(),
                check_interval: Duration::from_hours(6),
                agent_timeout: Duration::from_secs(5),
                agent_poll: Duration::from_millis(10),
            }),
        );
        let (_, admin) = app.create_token(NewToken::admin("ops")).await.unwrap();
        let (_, reader) = app
            .create_token(NewToken {
                scopes: [Scope::Read].into(),
                ..NewToken::admin("viewer")
            })
            .await
            .unwrap();
        Self {
            router: router(app.clone()),
            app,
            clock,
            feed,
            pool,
            dir,
            admin: admin.to_string(),
            reader: reader.to_string(),
        }
    }

    fn publish(&self, version: &str) {
        *self.feed.0.lock().unwrap() = Ok(release(version));
    }

    fn install_updater(&self) {
        std::fs::write(self.trigger(), "[Path]\n").unwrap();
    }

    fn trigger(&self) -> PathBuf {
        self.dir.path().join("zefir-updater.path")
    }

    fn request_file(&self) -> PathBuf {
        self.dir.path().join("update/request")
    }

    fn status_file(&self) -> PathBuf {
        self.dir.path().join("status.json")
    }

    async fn call(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
        token: &str,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{uri}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let request = match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn admin(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call(method, uri, body, &self.admin.clone()).await
    }

    async fn actions(&self) -> Vec<(String, String, Option<u16>)> {
        self.app
            .audit_log(100, None)
            .await
            .unwrap()
            .into_iter()
            .rev()
            .map(|e| (e.action, e.actor.kind.as_str().to_owned(), e.status))
            .collect()
    }

    fn write_run(&self, phase: UpdatePhase, to: &str, started_at: i64) -> UpdateRun {
        let mut run = UpdateRun::start(
            format!("{started_at}-1"),
            Version::parse("0.2.0").unwrap(),
            Some(Version::parse(to).unwrap()),
            Timestamp::from_millis(started_at),
        );
        run.phase = phase;
        if phase != UpdatePhase::Succeeded {
            run.error = Some("the services did not become healthy within 120 s".into());
        }
        std::fs::write(self.status_file(), encode_run(&run)).unwrap();
        run
    }

    /// Queues a deployment, as a running rollout would.
    async fn deployment_running(&self) {
        let (status, _) = self
            .admin("POST", "/projects", Some(json!({"name": "shop"})))
            .await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, service) = self
            .admin(
                "POST",
                "/projects/shop/services",
                Some(json!({"name": "api", "image": "nginx:1.27"})),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{service}");
        let service: ServiceId = service["id"].as_str().unwrap().parse().unwrap();
        let release = Release::new(
            ReleaseId::generate(),
            service,
            ImageRef::new("nginx:1.27").unwrap(),
            Timestamp::from_millis(NOW),
        );
        SqliteReleaseRepository::new(self.pool.clone())
            .insert(&release)
            .await
            .unwrap();
        SqliteDeploymentRepository::new(self.pool.clone())
            .insert(&Deployment {
                id: DeploymentId::generate(),
                service_id: service,
                release_id: release.id,
                node_id: None,
                rollout_id: None,
                status: DeploymentStatus::Pulling,
                trigger: DeployTrigger::Manual,
                started_at: Timestamp::from_millis(NOW),
                finished_at: None,
                error: None,
            })
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn the_status_is_readable_with_the_read_scope() {
    let h = Harness::new().await;
    let (status, body) = h.call("GET", "/update", None, &h.reader.clone()).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["current_version"], "0.2.0");
    assert_eq!(body["status"], "up_to_date");
    assert_eq!(body["available"], false);
    assert_eq!(body["latest"], Value::Null);
    assert_eq!(body["check_enabled"], true);
    assert_eq!(body["updater_installed"], false);
    assert_eq!(
        body["settings"],
        json!({"mode": "notify", "window": {"start": "03:00", "end": "05:00"}})
    );
    assert_eq!(body["request"], Value::Null);
    assert_eq!(body["last_run"], Value::Null);
}

#[tokio::test]
async fn changes_need_the_admin_scope_and_are_audited() {
    let h = Harness::new().await;
    let reader = h.reader.clone();
    for (method, uri, body) in [
        ("POST", "/update/check", None),
        ("POST", "/update/apply", None),
        (
            "PUT",
            "/update/settings",
            Some(json!({"mode": "automatic", "window": {"start": "01:00", "end": "02:00"}})),
        ),
    ] {
        let (status, _) = h.call(method, uri, body, &reader).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
    }
    assert_eq!(
        h.actions().await,
        [
            ("update.check".into(), "token".into(), Some(403)),
            ("update.apply".into(), "token".into(), Some(403)),
            ("update.settings_set".into(), "token".into(), Some(403)),
        ]
    );
}

#[tokio::test]
async fn a_check_finds_the_latest_release() {
    let h = Harness::new().await;
    h.publish("0.3.0");
    let (status, body) = h.admin("POST", "/update/check", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "available");
    assert_eq!(body["available"], true);
    assert_eq!(body["latest"]["version"], "0.3.0");
    assert_eq!(body["latest"]["name"], "Zefir 0.3.0");
    assert!(
        body["latest"]["notes"]
            .as_str()
            .unwrap()
            .contains("<script>"),
        "notes are data, shown as text"
    );
    assert_eq!(body["latest"]["installable"], true);
    assert_eq!(body["checked_at"], NOW);
    assert_eq!(body["check_error"], Value::Null);
    assert_eq!(
        h.actions().await,
        [("update.check".into(), "token".into(), Some(200))]
    );

    // Older, equal and prerelease versions are never offered.
    for version in ["0.1.9", "0.2.0", "0.3.0-rc.1"] {
        h.publish(version);
        let (_, body) = h.admin("POST", "/update/check", None).await;
        assert_eq!(body["status"], "up_to_date", "{version}");
    }
    h.publish("1.0.0");
    let (_, body) = h.admin("POST", "/update/check", None).await;
    assert_eq!(body["status"], "major_upgrade");
    assert_eq!(body["available"], false);
}

#[tokio::test]
async fn a_failed_check_is_shown_not_returned_as_an_error() {
    let h = Harness::new().await;
    h.publish("0.3.0");
    h.admin("POST", "/update/check", None).await;
    *h.feed.0.lock().unwrap() = Err(FeedError::Unavailable("GitHub answered 403".into()));
    let (status, body) = h.admin("POST", "/update/check", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["check_error"].as_str().unwrap().contains("403"));
    assert_eq!(
        body["latest"]["version"], "0.3.0",
        "the last known release stays"
    );
}

#[tokio::test]
async fn settings_are_validated_and_persisted() {
    let h = Harness::new().await;
    let (status, body) = h
        .admin(
            "PUT",
            "/update/settings",
            Some(json!({"mode": "automatic", "window": {"start": "22:30", "end": "01:00"}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body,
        json!({"mode": "automatic", "window": {"start": "22:30", "end": "01:00"}})
    );
    let (_, status_body) = h.admin("GET", "/update", None).await;
    assert_eq!(status_body["settings"], body);

    for bad in [
        json!({"mode": "sometimes", "window": {"start": "03:00", "end": "05:00"}}),
        json!({"mode": "notify", "window": {"start": "25:00", "end": "05:00"}}),
        json!({"mode": "notify", "window": {"start": "03:00", "end": "03:00"}}),
    ] {
        let (status, _) = h.admin("PUT", "/update/settings", Some(bad.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (status, _) = h
        .admin("PUT", "/update/settings", Some(json!({"mode": "off"})))
        .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "the window is required"
    );
    let actions = h.actions().await;
    assert_eq!(
        actions[0],
        ("update.settings_set".into(), "token".into(), Some(200))
    );
}

#[tokio::test]
async fn apply_writes_the_request_for_the_updater() {
    let h = Harness::new().await;
    let (status, body) = h.admin("POST", "/update/apply", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "nothing known yet: {body}");

    h.publish("0.3.0");
    h.admin("POST", "/update/check", None).await;
    let (status, body) = h.admin("POST", "/update/apply", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("install.sh"),
        "{body}"
    );
    assert!(!h.request_file().exists());

    h.install_updater();
    let (status, body) = h.admin("POST", "/update/apply", None).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["request"]["version"], "0.3.0");
    assert_eq!(
        std::fs::read_to_string(h.request_file()).unwrap(),
        "0.3.0\n"
    );

    let (status, body) = h.admin("POST", "/update/apply", None).await;
    assert_eq!(status, StatusCode::CONFLICT, "already requested: {body}");
    assert!(
        h.actions()
            .await
            .contains(&("update.apply".into(), "token".into(), Some(202)))
    );
}

#[tokio::test]
async fn apply_refuses_majors_and_running_deployments() {
    let h = Harness::new().await;
    h.install_updater();
    h.publish("1.0.0");
    h.admin("POST", "/update/check", None).await;
    let (status, body) = h.admin("POST", "/update/apply", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(body["error"].as_str().unwrap().contains("major"), "{body}");

    h.publish("0.3.0");
    h.admin("POST", "/update/check", None).await;
    h.deployment_running().await;
    let (status, body) = h.admin("POST", "/update/apply", None).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["error"].as_str().unwrap().contains("deployment"),
        "{body}"
    );
    assert!(!h.request_file().exists());
}

#[tokio::test]
async fn automatic_mode_requests_the_update_inside_the_window_only() {
    let h = Harness::new().await;
    h.install_updater();
    h.publish("0.3.0");
    h.admin(
        "PUT",
        "/update/settings",
        Some(json!({"mode": "automatic", "window": {"start": "10:00", "end": "11:00"}})),
    )
    .await;
    // 08:00: the tick checks (never checked before) and waits for 10:00.
    h.app.update_tick().await.unwrap();
    let (_, body) = h.admin("GET", "/update", None).await;
    assert_eq!(body["latest"]["version"], "0.3.0");
    assert_eq!(body["next_window_at"], NOW + 2 * 3_600_000);
    assert!(!h.request_file().exists());

    h.clock.advance(Duration::from_hours(2));
    h.app.update_tick().await.unwrap();
    assert_eq!(
        std::fs::read_to_string(h.request_file()).unwrap(),
        "0.3.0\n"
    );
    let actions = h.actions().await;
    assert_eq!(
        actions.last().unwrap(),
        &("update.request".into(), "system".into(), None)
    );
}

#[tokio::test]
async fn notify_mode_only_checks() {
    let h = Harness::new().await;
    h.install_updater();
    h.publish("0.3.0");
    h.app.update_tick().await.unwrap();
    let (_, body) = h.admin("GET", "/update", None).await;
    assert_eq!(body["status"], "available");
    assert_eq!(body["next_window_at"], Value::Null);
    assert!(!h.request_file().exists());

    // The next check waits for the interval.
    h.publish("0.4.0");
    h.clock.advance(Duration::from_hours(1));
    h.app.update_tick().await.unwrap();
    let (_, body) = h.admin("GET", "/update", None).await;
    assert_eq!(body["latest"]["version"], "0.3.0");
    h.clock.advance(Duration::from_hours(5));
    h.app.update_tick().await.unwrap();
    let (_, body) = h.admin("GET", "/update", None).await;
    assert_eq!(body["latest"]["version"], "0.4.0");
}

#[tokio::test]
async fn off_mode_never_checks_by_itself() {
    let h = Harness::new().await;
    h.publish("0.3.0");
    h.admin(
        "PUT",
        "/update/settings",
        Some(json!({"mode": "off", "window": {"start": "03:00", "end": "05:00"}})),
    )
    .await;
    h.app.update_tick().await.unwrap();
    let (_, body) = h.admin("GET", "/update", None).await;
    assert_eq!(body["checked_at"], Value::Null);
}

#[tokio::test]
async fn a_rolled_back_run_is_audited_and_skipped_by_automatic_mode() {
    let h = Harness::new().await;
    h.install_updater();
    h.publish("0.3.0");
    h.admin(
        "PUT",
        "/update/settings",
        Some(json!({"mode": "automatic", "window": {"start": "07:00", "end": "09:00"}})),
    )
    .await;
    h.app.update_tick().await.unwrap();
    assert!(h.request_file().exists(), "requested inside the window");
    std::fs::remove_file(h.request_file()).unwrap(); // the updater consumed it
    let run = h.write_run(UpdatePhase::RolledBack, "0.3.0", NOW + 1_000);

    h.clock.advance(Duration::from_mins(5));
    let reported = h.app.update_tick().await.unwrap();
    assert_eq!(reported, Some(run.clone()));
    let (_, body) = h.admin("GET", "/update", None).await;
    assert_eq!(body["request"], Value::Null);
    assert_eq!(body["skipped_version"], "0.3.0");
    assert_eq!(body["last_run"]["phase"], "rolled_back");
    assert!(
        body["last_run"]["error"]
            .as_str()
            .unwrap()
            .contains("healthy")
    );
    assert!(!h.request_file().exists(), "not requested again");
    assert!(
        h.actions()
            .await
            .contains(&("update.rolled_back".into(), "system".into(), None))
    );

    // Reported once.
    h.clock.advance(Duration::from_mins(1));
    assert_eq!(h.app.update_tick().await.unwrap(), None);

    // A newer release is applied again.
    h.publish("0.3.1");
    h.admin("POST", "/update/check", None).await;
    h.app.update_tick().await.unwrap();
    assert_eq!(
        std::fs::read_to_string(h.request_file()).unwrap(),
        "0.3.1\n"
    );
}

#[tokio::test]
async fn a_request_the_updater_never_picks_up_expires() {
    let h = Harness::new().await;
    h.install_updater();
    h.publish("0.3.0");
    h.admin("POST", "/update/check", None).await;
    let (status, _) = h.admin("POST", "/update/apply", None).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    h.clock.advance(Duration::from_mins(59));
    h.app.update_tick().await.unwrap();
    assert!(h.request_file().exists());
    h.clock.advance(Duration::from_mins(2));
    h.app.update_tick().await.unwrap();
    let (_, body) = h.admin("GET", "/update", None).await;
    assert_eq!(body["request"], Value::Null);
    assert!(!h.request_file().exists(), "the stale request is removed");
}

#[tokio::test]
async fn without_the_self_update_the_endpoints_are_unavailable() {
    let h = Harness::new().await;
    // A Control Plane built without `with_updates`.
    let app = Arc::new(ControlPlane::new(
        Repositories {
            projects: Arc::new(SqliteProjectRepository::new(h.pool.clone())),
            services: Arc::new(SqliteServiceRepository::new(h.pool.clone())),
            domains: Arc::new(SqliteDomainRepository::new(h.pool.clone())),
            secrets: Arc::new(SqliteSecretRepository::new(h.pool.clone())),
            registries: Arc::new(SqliteRegistryCredentialRepository::new(h.pool.clone())),
            releases: Arc::new(SqliteReleaseRepository::new(h.pool.clone())),
            deployments: Arc::new(SqliteDeploymentRepository::new(h.pool.clone())),
            tokens: Arc::new(SqliteApiTokenRepository::new(h.pool.clone())),
            webhooks: Arc::new(SqliteWebhookRepository::new(h.pool.clone())),
            users: Arc::new(SqliteUserRepository::new(h.pool.clone())),
            sessions: Arc::new(SqliteSessionRepository::new(h.pool.clone())),
            audit: Arc::new(SqliteAuditRepository::new(h.pool.clone())),
            nodes: Arc::new(SqliteNodeRepository::new(h.pool.clone())),
        },
        Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
        Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
        h.clock.clone(),
        ControlOptions::default(),
    ));
    let response = router(app)
        .oneshot(
            Request::builder()
                .uri("/api/v1/update")
                .header(header::AUTHORIZATION, format!("Bearer {}", h.admin))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
}
