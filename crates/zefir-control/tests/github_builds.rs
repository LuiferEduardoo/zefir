//! GitHub sources and builds on the server (plan 0009), through the HTTP API:
//! the App manifest and installation round trips and the API calls against a
//! mock GitHub server (the real client, no external network), the webhook's
//! signature, replay protection and push routing, and the build queue with a
//! fake image builder (one build at a time, supersession, redacted logs,
//! deployment pinned by image id, failures, restart recovery).
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::extract::connect_info::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::any;
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::github::GithubClient;
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository, SqliteBuildRepository,
    SqliteDeploymentRepository, SqliteDomainRepository, SqliteGitSourceRepository,
    SqliteGithubRepository, SqliteNodeRepository, SqliteProjectRepository,
    SqliteRegistryCredentialRepository, SqliteReleaseRepository, SqliteSecretRepository,
    SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_agent::{AgentError, DeployRequest, ServiceDefinition};
use zefir_control::agent::{LogLines, NodeAgent};
use zefir_control::app::{
    AuthOptions, BuildOptions, BuildPorts, ClientInfo, ControlOptions, ControlPlane, LocalAgent,
    NewToken, Repositories,
};
use zefir_control::http::router;
use zefir_control::webhook::sign_github;
use zefir_domain::ports::{
    BuildError, BuildLogSink, BuildRepository, BuildSecrets, BuildSpec, DeploymentRepository,
    ImageBuilder, LogOptions, ManualClock, ReleaseRepository,
};
use zefir_domain::{
    Build, BuildStatus, Deployment, DeploymentStatus, ImageRef, NodeName, Scope, SecretValue,
    Timestamp,
};

const NOW: i64 = 1_800_000_000;
const ORIGIN: &str = "https://zefir.example.com";
/// A throwaway RSA key (PKCS#8 PEM), generated once per test run: no private
/// key is ever committed (the repository ignores `*.pem`).
static PEM: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| {
    use aws_lc_rs::encoding::AsDer as _;
    use base64::Engine as _;
    let key = aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap();
    let der: aws_lc_rs::encoding::Pkcs8V1Der<'static> = key.as_der().unwrap();
    let body = base64::engine::general_purpose::STANDARD.encode(der.as_ref());
    let lines: Vec<&str> = body
        .as_bytes()
        .chunks(64)
        .map(|c| std::str::from_utf8(c).unwrap())
        .collect();
    format!(
        "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
        lines.join("\n")
    )
});
const WEBHOOK_SECRET: &str = "whsec-canary-value";
const TOKEN: &str = "ghs_installation-token-canary";
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const SHA2: &str = "89abcdef0123456789abcdef0123456789abcdef";
/// The service secret a build echoes, to check redaction.
const SERVICE_SECRET: &str = "npm-token-canary-value";
const PASSWORD: &str = "correct horse battery staple";
const COOKIE: &str = "__Host-zefir_session";

// --- Mock GitHub ----------------------------------------------------------------

#[derive(Clone, Default)]
struct Github {
    seen: Arc<Mutex<Vec<String>>>,
    archive: Arc<Mutex<Vec<u8>>>,
}

fn ok(value: Value) -> Response {
    (StatusCode::OK, axum::Json(value)).into_response()
}

async fn github(
    axum::extract::State(gh): axum::extract::State<Github>,
    request: Request<Body>,
) -> Response {
    let path = request
        .uri()
        .path_and_query()
        .map(ToString::to_string)
        .unwrap_or_default();
    let method = request.method().to_string();
    let auth = request
        .headers()
        .get(header::AUTHORIZATION)
        .map(|v| v.to_str().unwrap().to_owned());
    gh.seen.lock().unwrap().push(format!("{method} {path}"));
    let installation = auth.as_deref() == Some(&format!("Bearer {TOKEN}"));
    let app = auth.as_deref().is_some_and(|a| a.starts_with("Bearer ey"));
    match (method.as_str(), path.as_str()) {
        ("POST", "/app-manifests/good-code/conversions") => ok(json!({
            "id": 77, "slug": "zefir-example", "name": "Zefir zefir.example.com",
            "html_url": "https://github.com/apps/zefir-example",
            "client_id": "Iv1.x", "client_secret": "client-secret-canary",
            "webhook_secret": WEBHOOK_SECRET, "pem": PEM.as_str(),
            "owner": {"login": "acme", "type": "Organization"}
        })),
        ("GET", "/app/installations/5") if app => ok(json!({
            "id": 5, "app_id": 77, "repository_selection": "selected",
            "account": {"login": "acme", "type": "Organization"}
        })),
        ("GET", "/app/installations/6") if app => ok(json!({
            "id": 6, "app_id": 1, "repository_selection": "all",
            "account": {"login": "mallory", "type": "User"}
        })),
        ("GET", p) if p.starts_with("/app/installations?") && app => ok(json!([{
            "id": 5, "app_id": 77, "repository_selection": "all",
            "account": {"login": "acme", "type": "Organization"}
        }])),
        ("POST", "/app/installations/5/access_tokens") if app => {
            ok(json!({"token": TOKEN, "expires_at": "2099-01-01T00:00:00Z"}))
        }
        ("GET", p) if p.starts_with("/installation/repositories?") && installation => ok(json!({
            "total_count": 1,
            "repositories": [{"id": 42, "full_name": "acme/web", "default_branch": "main", "private": true}]
        })),
        ("GET", p) if p.starts_with("/repos/acme/web/branches?") && installation => {
            ok(json!([{"name": "main"}, {"name": "dev"}]))
        }
        ("GET", "/repos/acme/web/commits/main") if installation => ok(json!({
            "sha": SHA2, "commit": {"message": "feat: latest", "author": {"name": "Ada"}}
        })),
        ("GET", p) if p == format!("/repos/acme/web/commits/{SHA}") && installation => ok(json!({
            "sha": SHA, "commit": {"message": "fix: older", "author": {"name": "Grace"}}
        })),
        ("GET", p) if p.starts_with("/repos/acme/web/tarball/") && installation => {
            (StatusCode::OK, gh.archive.lock().unwrap().clone()).into_response()
        }
        _ => (
            StatusCode::NOT_FOUND,
            axum::Json(json!({"message": "Not Found"})),
        )
            .into_response(),
    }
}

async fn serve_github() -> (Github, SocketAddr) {
    let gh = Github::default();
    let dir = tempfile::tempdir().unwrap();
    let archive = zefir_adapters::test_support::github_archive(
        dir.path(),
        &[("Dockerfile", "FROM scratch\n")],
    );
    *gh.archive.lock().unwrap() = std::fs::read(archive).unwrap();
    let app = Router::new().fallback(any(github)).with_state(gh.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (gh, addr)
}

// --- Fakes ----------------------------------------------------------------------

/// Builds instantly (once allowed by `gate`): echoes a secret to the log,
/// records specs and secrets, and tracks how many builds run at once.
struct FakeBuilder {
    gate: Semaphore,
    running: AtomicUsize,
    max_running: AtomicUsize,
    specs: Mutex<Vec<(BuildSpec, BTreeSet<String>)>>,
    fail: Mutex<Option<String>>,
    removed: Mutex<Vec<String>>,
    pruned: AtomicUsize,
}

impl FakeBuilder {
    fn new() -> Self {
        Self {
            gate: Semaphore::new(1_000),
            running: AtomicUsize::new(0),
            max_running: AtomicUsize::new(0),
            specs: Mutex::default(),
            fail: Mutex::default(),
            removed: Mutex::default(),
            pruned: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl ImageBuilder for FakeBuilder {
    async fn build(
        &self,
        spec: &BuildSpec,
        secrets: &BuildSecrets,
        log: &dyn BuildLogSink,
    ) -> Result<ImageRef, BuildError> {
        let now = self.running.fetch_add(1, Ordering::SeqCst) + 1;
        self.max_running.fetch_max(now, Ordering::SeqCst);
        assert!(spec.source_archive.exists(), "the source was downloaded");
        log.line("#1 [1/2] FROM scratch");
        log.line(&format!("#2 echo token={SERVICE_SECRET}"));
        self.specs
            .lock()
            .unwrap()
            .push((spec.clone(), secrets.keys().cloned().collect()));
        self.gate.acquire().await.unwrap().forget();
        self.running.fetch_sub(1, Ordering::SeqCst);
        if let Some(reason) = self.fail.lock().unwrap().clone() {
            log.line("#2 ERROR: exit code: 1");
            return Err(BuildError::Failed(reason));
        }
        let n = self.specs.lock().unwrap().len();
        Ok(ImageRef::image_id(&format!("sha256:{n:064x}")).unwrap())
    }

    async fn prune_cache(&self, _max_bytes: u64) -> Result<u64, BuildError> {
        self.pruned.fetch_add(1, Ordering::SeqCst);
        Ok(0)
    }

    async fn remove_image(&self, image: &ImageRef) -> Result<bool, BuildError> {
        self.removed.lock().unwrap().push(image.to_string());
        Ok(true)
    }
}

/// Completes deployments instantly and records them.
struct FakeAgent {
    deployments: Arc<SqliteDeploymentRepository>,
    releases: Arc<SqliteReleaseRepository>,
    requests: Mutex<Vec<DeployRequest>>,
}

#[async_trait]
impl NodeAgent for FakeAgent {
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        self.requests.lock().unwrap().push(request.clone());
        let mut deployment = request.deployment;
        let at = Timestamp::from_millis(NOW * 1_000);
        for status in [
            DeploymentStatus::Pulling,
            DeploymentStatus::StartingCandidate,
            DeploymentStatus::Probing,
            DeploymentStatus::CuttingOver,
            DeploymentStatus::Draining,
            DeploymentStatus::Succeeded,
        ] {
            deployment.transition(status, at, None).unwrap();
        }
        self.deployments.update(&deployment).await.unwrap();
        self.releases
            .mark_deployed(request.release.id, None, at)
            .await
            .unwrap();
        Ok(deployment)
    }

    async fn recover(
        &self,
        deployment: Deployment,
        _definition: ServiceDefinition,
    ) -> Result<Deployment, AgentError> {
        Ok(deployment)
    }

    async fn start(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }

    async fn stop(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }

    async fn restart(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }

    async fn remove(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }

    async fn sync_route(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }

    async fn logs(
        &self,
        _d: ServiceDefinition,
        _options: LogOptions,
    ) -> Result<LogLines, AgentError> {
        Err(AgentError::Unavailable("no logs".to_owned()))
    }
}

// --- Harness --------------------------------------------------------------------

struct Harness {
    app: Arc<ControlPlane>,
    router: Router,
    builder: Arc<FakeBuilder>,
    agent: Arc<FakeAgent>,
    builds: Arc<SqliteBuildRepository>,
    /// Every request the mock GitHub received.
    github: Github,
    token: String,
    shutdown: CancellationToken,
    _work: tempfile::TempDir,
}

struct Session {
    cookie: String,
    csrf: String,
}

async fn harness_with(public_url: Option<&str>, run_worker: bool) -> Harness {
    let (github, addr) = serve_github().await;
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let deployments = Arc::new(SqliteDeploymentRepository::new(pool.clone()));
    let releases = Arc::new(SqliteReleaseRepository::new(pool.clone()));
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        registries: Arc::new(SqliteRegistryCredentialRepository::new(pool.clone())),
        releases: releases.clone(),
        deployments: deployments.clone(),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
        nodes: Arc::new(SqliteNodeRepository::new(pool.clone())),
    };
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW * 1_000)));
    let builder = Arc::new(FakeBuilder::new());
    let builds = Arc::new(SqliteBuildRepository::new(pool.clone()));
    let work = tempfile::tempdir().unwrap();
    let api = GithubClient::new(
        &format!("http://127.0.0.1:{}", addr.port()),
        Duration::from_secs(5),
        clock.clone(),
    )
    .unwrap();
    let ports = BuildPorts {
        github: Arc::new(SqliteGithubRepository::new(pool.clone())),
        sources: Arc::new(SqliteGitSourceRepository::new(pool.clone())),
        builds: builds.clone(),
        api: Arc::new(api),
        builder: Some(builder.clone()),
        options: BuildOptions {
            web_url: "https://github.example".to_owned(),
            work_dir: work.path().join("builds"),
            timeout: Duration::from_secs(5),
            max_source_bytes: 1 << 20,
            log_max_bytes: 1 << 20,
            cache_max_bytes: 1 << 30,
            keep_images: 1,
            flush_interval: Duration::from_millis(20),
        },
    };
    let options = ControlOptions {
        auth: AuthOptions {
            public_origin: public_url.map(str::to_owned),
            ..AuthOptions::default()
        },
        ..ControlOptions::default()
    };
    let shutdown = CancellationToken::new();
    let app = Arc::new(
        ControlPlane::new(
            repos,
            Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
            Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
            clock.clone(),
            options,
        )
        .with_shutdown(shutdown.clone())
        .with_builds(ports),
    );
    let agent = Arc::new(FakeAgent {
        deployments,
        releases,
        requests: Mutex::default(),
    });
    app.start_fleet(Some(LocalAgent {
        name: NodeName::new("local").unwrap(),
        agent: agent.clone(),
    }))
    .await
    .unwrap();
    if run_worker {
        tokio::spawn(Arc::clone(&app).run_builds(shutdown.clone()));
    }
    let (_, token) = app.create_token(NewToken::admin("tests")).await.unwrap();
    Harness {
        router: router(app.clone()),
        app,
        builder,
        agent,
        builds,
        github,
        token: token.to_string(),
        shutdown,
        _work: work,
    }
}

async fn harness() -> Harness {
    harness_with(Some(ORIGIN), true).await
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Harness {
    async fn send(&self, request: axum::http::request::Builder, body: Body) -> Response {
        let mut request = request.body(body).unwrap();
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 1], 40_000))));
        self.router.clone().oneshot(request).await.unwrap()
    }

    async fn api(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{uri}"))
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::CONTENT_TYPE, "application/json");
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        json_of(self.send(request, body).await).await
    }

    async fn login(&self) -> Session {
        self.app
            .create_user("admin", SecretValue::new(PASSWORD), Scope::Admin)
            .await
            .unwrap();
        let grant = self
            .app
            .login(
                "admin",
                SecretValue::new(PASSWORD),
                ClientInfo {
                    ip: None,
                    user_agent: None,
                },
            )
            .await
            .unwrap();
        Session {
            cookie: grant.cookie.to_string(),
            csrf: grant.session.csrf_token.clone(),
        }
    }

    async fn as_session(
        &self,
        session: &Session,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{uri}"))
            .header(header::COOKIE, format!("{COOKIE}={}", session.cookie))
            .header("X-CSRF-Token", &session.csrf)
            .header(header::CONTENT_TYPE, "application/json");
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        json_of(self.send(request, body).await).await
    }

    /// A browser GET (no session cookie: GitHub's redirect is cross-site);
    /// returns the status and the `Location`.
    async fn browser(&self, uri: &str) -> (StatusCode, String) {
        let response = self
            .send(
                Request::builder().uri(format!("/api/v1{uri}")),
                Body::empty(),
            )
            .await;
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|l| l.to_str().unwrap().to_owned())
            .unwrap_or_default();
        (response.status(), location)
    }

    async fn hook(
        &self,
        event: &str,
        delivery: &str,
        body: &Value,
        secret: &str,
    ) -> (StatusCode, Value) {
        let body = body.to_string();
        let request = Request::builder()
            .method("POST")
            .uri("/api/v1/hooks/github")
            .header(header::CONTENT_TYPE, "application/json")
            .header("X-GitHub-Event", event)
            .header("X-GitHub-Delivery", delivery)
            .header("X-GitHub-Hook-Installation-Target-ID", "77")
            .header(
                "X-Hub-Signature-256",
                sign_github(secret.as_bytes(), body.as_bytes()),
            );
        json_of(self.send(request, Body::from(body)).await).await
    }

    /// Connects the App and installs it on `acme` (installation 5), through
    /// both browser round trips. Returns the app's Zefir id.
    async fn connect(&self) -> String {
        let session = self.login().await;
        let (status, start) = self
            .as_session(&session, "POST", "/github/apps/manifest", Some(json!({})))
            .await;
        assert_eq!(status, StatusCode::OK, "{start}");
        let state = start["state"].as_str().unwrap();
        let (status, location) = self
            .browser(&format!("/github/callback?code=good-code&state={state}"))
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER);
        assert_eq!(location, "/settings/git-sources?github=connected");
        let (_, apps) = self.api("GET", "/github", None).await;
        let id = apps["apps"][0]["id"].as_str().unwrap().to_owned();
        let (status, install) = self
            .as_session(
                &session,
                "POST",
                &format!("/github/apps/{id}/install"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{install}");
        let url = install["url"].as_str().unwrap();
        let state = url.split("state=").nth(1).unwrap();
        let (_, location) = self
            .browser(&format!(
                "/github/setup?installation_id=5&setup_action=install&state={state}"
            ))
            .await;
        assert_eq!(location, "/settings/git-sources?github=installed");
        id
    }

    /// Project `shop` with service `web` built from `acme/web@main` (and a
    /// service secret it uses as a build secret).
    async fn web_service(&self, app_id: &str) {
        let (status, _) = self
            .api("POST", "/projects", Some(json!({ "name": "shop" })))
            .await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, body) = self
            .api(
                "POST",
                "/projects/shop/services",
                Some(json!({
                    "name": "web",
                    "port": 8080,
                    "source": {
                        "type": "github", "app_id": app_id, "installation_id": 5,
                        "repository": "acme/web", "repository_id": 42, "branch": "main",
                        "build_args": { "NODE_ENV": "production" },
                        "build_secrets": ["NPM_TOKEN"],
                    },
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        assert_eq!(body["image"], "zefir-build/shop/web");
        assert_eq!(body["source"]["type"], "github");
        assert_eq!(body["source"]["dockerfile"], "Dockerfile");
        let (status, body) = self
            .api(
                "PUT",
                "/projects/shop/services/web/secrets/NPM_TOKEN",
                Some(json!({ "value": SERVICE_SECRET })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }

    async fn wait_build(&self, id: &str) -> Build {
        let id = id.parse().unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let build = self.builds.get(id).await.unwrap().unwrap();
                if build.status.is_terminal() {
                    // Let the worker save the log and clean up.
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    return self.builds.get(id).await.unwrap().unwrap();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the build did not finish")
    }
}

async fn json_of(response: Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn push(branch: &str, sha: &str) -> Value {
    json!({
        "ref": format!("refs/heads/{branch}"),
        "after": sha,
        "deleted": false,
        "repository": { "id": 42, "full_name": "acme/web" },
        "head_commit": { "id": sha, "message": "feat: pushed", "author": { "name": "Linus" } },
        "installation": { "id": 5 },
    })
}

// --- Tests ----------------------------------------------------------------------

#[tokio::test]
async fn the_manifest_flow_creates_an_app_with_sealed_secrets() {
    let h = harness().await;
    let session = h.login().await;

    // The manifest needs a dashboard session (the state is bound to it).
    let (status, _) = h
        .api("POST", "/github/apps/manifest", Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, start) = h
        .as_session(
            &session,
            "POST",
            "/github/apps/manifest",
            Some(json!({ "organization": "acme" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let state = start["state"].as_str().unwrap();
    assert_eq!(
        start["post_url"],
        format!("https://github.example/organizations/acme/settings/apps/new?state={state}")
    );
    let manifest = &start["manifest"];
    assert_eq!(
        manifest["redirect_url"],
        format!("{ORIGIN}/api/v1/github/callback")
    );
    assert_eq!(
        manifest["setup_url"],
        format!("{ORIGIN}/api/v1/github/setup")
    );
    assert_eq!(
        manifest["hook_attributes"]["url"],
        format!("{ORIGIN}/api/v1/hooks/github")
    );
    assert_eq!(manifest["public"], false);
    assert_eq!(
        manifest["default_permissions"],
        json!({"contents": "read", "metadata": "read"})
    );
    assert_eq!(manifest["default_events"], json!(["push"]));

    // A forged state and a missing code are refused.
    let (_, location) = h
        .browser("/github/callback?code=good-code&state=forged")
        .await;
    assert_eq!(
        location,
        "/settings/git-sources?github=error&reason=invalid-state"
    );
    let (_, location) = h.browser("/github/callback?state=x").await;
    assert!(location.contains("missing-code"), "{location}");

    let (status, location) = h
        .browser(&format!("/github/callback?code=good-code&state={state}"))
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER);
    assert_eq!(location, "/settings/git-sources?github=connected");
    // The state is single use.
    let (_, location) = h
        .browser(&format!("/github/callback?code=good-code&state={state}"))
        .await;
    assert!(location.contains("invalid-state"), "{location}");

    let (status, body) = h.api("GET", "/github", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["enabled"], true);
    assert_eq!(body["builds"], true);
    assert_eq!(body["webhook_url"], format!("{ORIGIN}/api/v1/hooks/github"));
    assert_eq!(body["apps"][0]["slug"], "zefir-example");
    assert_eq!(body["apps"][0]["app_id"], 77);
    let text = body.to_string();
    for secret in [WEBHOOK_SECRET, "client-secret-canary", "PRIVATE KEY"] {
        assert!(!text.contains(secret), "the API returned {secret}");
    }
    // The audit log names the connection.
    let (_, audit) = h.api("GET", "/audit", None).await;
    let actions: Vec<&str> = audit
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|e| e["action"].as_str())
        .collect();
    assert!(actions.contains(&"github.app_connected"), "{actions:?}");
    assert!(actions.contains(&"github.manifest"), "{actions:?}");
}

#[tokio::test]
async fn a_callback_is_refused_once_its_user_is_demoted() {
    let h = harness().await;
    let session = h.login().await;
    let (status, start) = h
        .as_session(&session, "POST", "/github/apps/manifest", Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::OK, "{start}");
    let state = start["state"].as_str().unwrap();

    let (_, users) = h.api("GET", "/users", None).await;
    let id = users[0]["id"].as_str().unwrap();
    h.app
        .create_user("other", SecretValue::new(PASSWORD), Scope::Admin)
        .await
        .unwrap();
    let demotion = Some(json!({ "role": "deploy" }));
    let (status, _) = h.api("PATCH", &format!("/users/{id}"), demotion).await;
    assert_eq!(status, StatusCode::OK);

    let (_, location) = h
        .browser(&format!("/github/callback?code=good-code&state={state}"))
        .await;
    assert!(location.contains("invalid-state"), "{location}");
    let (_, github) = h.api("GET", "/github", None).await;
    assert_eq!(github["apps"], json!([]));
}

#[tokio::test]
async fn the_manifest_needs_a_public_url() {
    let h = harness_with(None, false).await;
    let session = h.login().await;
    let (status, body) = h
        .as_session(&session, "POST", "/github/apps/manifest", Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert!(
        body["error"].as_str().unwrap().contains("auth.public_url"),
        "{body}"
    );
}

#[tokio::test]
async fn installations_are_recorded_only_with_a_valid_state_and_a_confirmed_installation() {
    let h = harness().await;
    let app_id = h.connect().await;
    let (_, body) = h.api("GET", "/github", None).await;
    let installations = &body["apps"][0]["installations"];
    assert_eq!(installations[0]["id"], 5);
    assert_eq!(installations[0]["account"], "acme");

    // Without a state, or for an installation of another app, nothing is recorded.
    let (_, location) = h.browser("/github/setup?installation_id=6").await;
    assert!(location.contains("github=unverified"), "{location}");
    let session = h.login_again().await;
    let (_, install) = h
        .as_session(
            &session,
            "POST",
            &format!("/github/apps/{app_id}/install"),
            None,
        )
        .await;
    let state = install["url"]
        .as_str()
        .unwrap()
        .split("state=")
        .nth(1)
        .unwrap()
        .to_owned();
    let (_, location) = h
        .browser(&format!("/github/setup?installation_id=6&state={state}"))
        .await;
    assert!(location.contains("github=unverified"), "{location}");
    let (_, body) = h.api("GET", "/github", None).await;
    assert_eq!(
        body["apps"][0]["installations"].as_array().unwrap().len(),
        1
    );

    // Sync asks GitHub for the list.
    let (status, synced) = h
        .api("POST", &format!("/github/apps/{app_id}/sync"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{synced}");
    assert_eq!(synced["installations"][0]["repository_selection"], "all");

    // Pickers.
    let (status, repos) = h
        .api("GET", "/github/installations/5/repositories", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{repos}");
    assert_eq!(repos[0]["full_name"], "acme/web");
    assert_eq!(repos[0]["id"], 42);
    let (status, branches) = h
        .api(
            "GET",
            "/github/installations/5/branches?repository=acme/web",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{branches}");
    assert_eq!(branches, json!(["main", "dev"]));
    let (status, _) = h
        .api("GET", "/github/installations/99/repositories", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

impl Harness {
    /// A second login of the existing `admin` user.
    async fn login_again(&self) -> Session {
        let grant = self
            .app
            .login(
                "admin",
                SecretValue::new(PASSWORD),
                ClientInfo {
                    ip: None,
                    user_agent: None,
                },
            )
            .await
            .unwrap();
        Session {
            cookie: grant.cookie.to_string(),
            csrf: grant.session.csrf_token.clone(),
        }
    }
}

#[tokio::test]
async fn webhooks_are_verified_deduplicated_and_routed_by_repository_and_branch() {
    let h = harness().await;
    let app_id = h.connect().await;
    h.web_service(&app_id).await;
    h.builder.gate.forget_permits(1_000);

    // Bad signature, missing headers: 401, nothing queued.
    let (status, _) = h.hook("push", "d-1", &push("main", SHA), "wrong").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = h.hook("push", "", &push("main", SHA), WEBHOOK_SECRET).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(h.app.recent_builds(10).await.unwrap(), Vec::<Build>::new());

    let (status, body) = h
        .hook("ping", "d-0", &json!({"zen": "hi"}), WEBHOOK_SECRET)
        .await;
    assert_eq!((status, body), (StatusCode::OK, json!({"status": "pong"})));

    let (status, body) = h
        .hook("push", "d-1", &push("main", SHA), WEBHOOK_SECRET)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    let builds = body["builds"].as_array().unwrap();
    assert_eq!(builds.len(), 1);
    assert_eq!(builds[0]["commit"]["sha"], SHA);
    assert_eq!(builds[0]["commit"]["message"], "feat: pushed");
    assert_eq!(builds[0]["trigger"], "push");

    // The same delivery again does nothing.
    let (status, body) = h
        .hook("push", "d-1", &push("main", SHA), WEBHOOK_SECRET)
        .await;
    assert_eq!(
        (status, body),
        (StatusCode::OK, json!({"status": "duplicate"}))
    );
    // Another branch, a tag, a deleted branch: nothing to build.
    let (status, body) = h
        .hook("push", "d-2", &push("dev", SHA), WEBHOOK_SECRET)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert_eq!(body["builds"], json!([]));
    let mut tag = push("main", SHA);
    tag["ref"] = json!("refs/tags/v1");
    assert_eq!(
        h.hook("push", "d-3", &tag, WEBHOOK_SECRET).await.0,
        StatusCode::NO_CONTENT
    );
    let mut deleted = push("main", &"0".repeat(40));
    deleted["deleted"] = json!(true);
    assert_eq!(
        h.hook("push", "d-4", &deleted, WEBHOOK_SECRET).await.0,
        StatusCode::NO_CONTENT
    );
    // Other events are ignored.
    assert_eq!(
        h.hook("issues", "d-5", &json!({}), WEBHOOK_SECRET).await.0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(h.app.recent_builds(10).await.unwrap().len(), 1);

    // Installation events keep the list in sync.
    let (status, _) = h
        .hook(
            "installation",
            "d-6",
            &json!({"action": "suspend", "installation": {"id": 5, "account": {"login": "acme", "type": "Organization"}, "repository_selection": "all", "suspended_at": "2026-12-23T00:00:00Z"}}),
            WEBHOOK_SECRET,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = h.api("GET", "/github", None).await;
    assert_eq!(body["apps"][0]["installations"][0]["suspended"], true);
    let (status, _) = h
        .hook(
            "installation",
            "d-7",
            &json!({"action": "deleted", "installation": {"id": 5}}),
            WEBHOOK_SECRET,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = h.api("GET", "/github", None).await;
    assert_eq!(body["apps"][0]["installations"], json!([]));
    h.builder.gate.add_permits(1_000);
}

#[tokio::test]
async fn a_push_is_built_redacted_and_deployed_pinned_to_its_image_id() {
    let h = harness().await;
    let app_id = h.connect().await;
    h.web_service(&app_id).await;

    let (_, body) = h
        .hook("push", "d-1", &push("main", SHA), WEBHOOK_SECRET)
        .await;
    let id = body["builds"][0]["id"].as_str().unwrap().to_owned();
    let build = h.wait_build(&id).await;
    assert_eq!(build.status, BuildStatus::Succeeded, "{:?}", build.error);
    assert_eq!(
        build.image.as_ref().map(ToString::to_string).as_deref(),
        Some("zefir-build/shop/web:0123456789ab")
    );
    let image_id = build.image_id.clone().unwrap();
    assert!(build.rollout_id.is_some());

    // The builder got the context, the Dockerfile, the build args and the secret.
    let (spec, secrets) = h.builder.specs.lock().unwrap()[0].clone();
    assert_eq!(spec.dockerfile, "Dockerfile");
    assert_eq!(
        spec.build_args.get("NODE_ENV").map(String::as_str),
        Some("production")
    );
    assert_eq!(secrets, BTreeSet::from(["NPM_TOKEN".to_owned()]));
    assert_eq!(
        spec.labels.get("dev.zefir.build").unwrap(),
        &build.id.to_string()
    );
    // Its private directory is gone.
    assert!(!spec.work_dir.exists(), "{}", spec.work_dir.display());
    assert!(
        h.github
            .seen
            .lock()
            .unwrap()
            .contains(&format!("GET /repos/acme/web/tarball/{SHA}")),
        "the commit's archive was downloaded"
    );

    // The deployment pins the image id and carries no registry credential.
    let request = h.agent.requests.lock().unwrap()[0].clone();
    assert_eq!(request.release.digest.as_ref(), Some(&image_id));
    assert_eq!(request.release.pinned_image(), &image_id);
    assert!(request.registry_auth.is_none());
    assert_eq!(request.deployment.trigger.as_str(), "webhook");

    // The log is stored, with the secret redacted.
    let response = h
        .send(
            Request::builder()
                .uri(format!("/api/v1/builds/{id}/logs"))
                .header(header::AUTHORIZATION, format!("Bearer {}", h.token)),
            Body::empty(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let text = String::from_utf8(
        response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec(),
    )
    .unwrap();
    assert!(text.contains("#1 [1/2] FROM scratch"), "{text}");
    assert!(text.contains("token=***"), "{text}");
    assert!(!text.contains(SERVICE_SECRET), "{text}");
    assert!(text.contains("event: end"), "{text}");
    assert!(text.contains("\"status\":\"succeeded\""), "{text}");

    // The service shows its source and last build.
    let (_, service) = h.api("GET", "/projects/shop/services/web", None).await;
    assert_eq!(service["source"]["repository"], "acme/web");
    assert_eq!(service["last_build"]["commit"]["short_sha"], "0123456789ab");
    assert_eq!(service["last_build"]["status"], "succeeded");
    let (_, builds) = h
        .api("GET", "/projects/shop/services/web/builds", None)
        .await;
    assert_eq!(builds[0]["image_id"], image_id.to_string());
    assert!(h.builder.pruned.load(Ordering::SeqCst) >= 1);
}

#[tokio::test]
async fn manual_builds_resolve_the_branch_or_a_commit_and_run_one_at_a_time() {
    let h = harness().await;
    let app_id = h.connect().await;
    h.web_service(&app_id).await;
    h.builder.gate.forget_permits(1_000);

    // The branch head.
    let (status, first) = h
        .api(
            "POST",
            "/projects/shop/services/web/builds",
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    assert_eq!(first["commit"]["sha"], SHA2);
    assert_eq!(first["commit"]["author"], "Ada");
    assert_eq!(first["trigger"], "manual");
    // A specific commit, build only.
    let (status, second) = h
        .api(
            "POST",
            "/projects/shop/services/web/builds",
            Some(json!({ "commit": SHA, "deploy": false })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{second}");
    assert_eq!(second["commit"]["sha"], SHA);
    // An unknown commit is a 404.
    let (status, _) = h
        .api(
            "POST",
            "/projects/shop/services/web/builds",
            Some(json!({ "commit": "nope" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // The first one runs; the second waits.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let first_id = first["id"].as_str().unwrap();
    let second_id = second["id"].as_str().unwrap();
    assert_eq!(
        h.app.build(second_id).await.unwrap().status,
        BuildStatus::Queued
    );
    h.builder.gate.add_permits(1);
    h.wait_build(first_id).await;
    h.builder.gate.add_permits(1);
    let done = h.wait_build(second_id).await;
    assert_eq!(done.status, BuildStatus::Succeeded);
    assert_eq!(done.rollout_id, None, "built only");
    assert_eq!(h.builder.max_running.load(Ordering::SeqCst), 1);
    assert_eq!(h.agent.requests.lock().unwrap().len(), 1);
    // Older images beyond `keep_images` are removed.
    assert_eq!(
        h.builder.removed.lock().unwrap().clone(),
        Vec::<String>::new(),
        "the first build's image is a retained release"
    );
}

#[tokio::test]
async fn a_newer_push_supersedes_a_queued_build() {
    let h = harness().await;
    let app_id = h.connect().await;
    h.web_service(&app_id).await;
    h.builder.gate.forget_permits(1_000);
    let (_, first) = h
        .hook("push", "d-1", &push("main", SHA), WEBHOOK_SECRET)
        .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (_, second) = h
        .hook("push", "d-2", &push("main", SHA2), WEBHOOK_SECRET)
        .await;
    let (_, third) = h
        .hook("push", "d-3", &push("main", SHA), WEBHOOK_SECRET)
        .await;
    let second = second["builds"][0]["id"].as_str().unwrap();
    let cancelled = h.app.build(second).await.unwrap();
    assert_eq!(cancelled.status, BuildStatus::Cancelled);
    assert_eq!(
        cancelled.error.as_deref(),
        Some("superseded by 0123456789ab")
    );
    h.builder.gate.add_permits(1_000);
    let first = h
        .wait_build(first["builds"][0]["id"].as_str().unwrap())
        .await;
    let third = h
        .wait_build(third["builds"][0]["id"].as_str().unwrap())
        .await;
    assert_eq!(first.status, BuildStatus::Succeeded);
    assert_eq!(third.status, BuildStatus::Succeeded);
    assert_eq!(h.builder.specs.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn failed_builds_keep_their_log_and_deploy_nothing() {
    let h = harness().await;
    let app_id = h.connect().await;
    h.web_service(&app_id).await;
    *h.builder.fail.lock().unwrap() = Some("process \"/bin/sh -c make\" exited 1".to_owned());
    let (_, body) = h
        .hook("push", "d-1", &push("main", SHA), WEBHOOK_SECRET)
        .await;
    let id = body["builds"][0]["id"].as_str().unwrap();
    let build = h.wait_build(id).await;
    assert_eq!(build.status, BuildStatus::Failed);
    assert!(build.error.unwrap().contains("exited 1"));
    assert!(h.agent.requests.lock().unwrap().is_empty());
    let log = h.app.build_log(id).await.unwrap();
    assert!(log.live.is_none());
    assert!(
        log.lines.iter().any(|l| l.contains("ERROR: exit code: 1")),
        "{:?}",
        log.lines
    );
    assert!(log.lines.iter().any(|l| l.starts_with("build failed:")));
}

#[tokio::test]
async fn sources_are_validated() {
    let h = harness().await;
    let app_id = h.connect().await;
    h.api("POST", "/projects", Some(json!({ "name": "shop" })))
        .await;
    let source = |installation: u64, branch: &str| {
        json!({
            "type": "github", "app_id": app_id, "installation_id": installation,
            "repository": "acme/web", "repository_id": 42, "branch": branch,
        })
    };
    for (body, expected) in [
        (
            json!({"name": "a", "source": source(99, "main")}),
            StatusCode::NOT_FOUND,
        ),
        (
            json!({"name": "b", "source": source(5, "bad..branch")}),
            StatusCode::BAD_REQUEST,
        ),
        (
            json!({"name": "c", "source": {"type": "github", "app_id": app_id, "installation_id": 5,
                "repository": "acme/web", "repository_id": 42, "branch": "main",
                "context": "apps/web", "dockerfile": "Dockerfile"}}),
            StatusCode::BAD_REQUEST,
        ),
        (
            // The placement must resolve to this Control Plane's node.
            json!({"name": "d", "placement": "node:elsewhere", "source": source(5, "main")}),
            StatusCode::CONFLICT,
        ),
        (json!({"name": "e"}), StatusCode::BAD_REQUEST),
    ] {
        let (status, reply) = h
            .api("POST", "/projects/shop/services", Some(body.clone()))
            .await;
        assert_eq!(status, expected, "{body} → {reply}");
    }
    // Nothing half-created.
    let (_, services) = h.api("GET", "/projects/shop/services", None).await;
    assert_eq!(services, json!([]));

    // A service that deploys images can switch to GitHub and back.
    let (status, _) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({"name": "api", "image": "ghcr.io/acme/api:1"})),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = h
        .api(
            "PUT",
            "/projects/shop/services/api",
            Some(json!({"source": source(5, "main")})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"]["branch"], "main");
    assert_eq!(body["image"], "ghcr.io/acme/api:1", "the image is kept");
    // The app cannot be removed while a service uses it.
    let (status, _) = h
        .api("DELETE", &format!("/github/apps/{app_id}"), None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, body) = h
        .api(
            "PUT",
            "/projects/shop/services/api",
            Some(json!({"source": null})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], json!({"type": "image"}));
    let (status, body) = h
        .api("POST", "/projects/shop/services/api/builds", None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, _) = h
        .api("DELETE", &format!("/github/apps/{app_id}"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn builds_left_unfinished_by_a_restart_fail() {
    let h = harness_with(Some(ORIGIN), false).await;
    let app_id = h.connect().await;
    h.web_service(&app_id).await;
    let (_, body) = h
        .hook("push", "d-1", &push("main", SHA), WEBHOOK_SECRET)
        .await;
    let id = body["builds"][0]["id"].as_str().unwrap();
    assert_eq!(h.app.recover_builds().await.unwrap(), 1);
    let build = h.app.build(id).await.unwrap();
    assert_eq!(build.status, BuildStatus::Failed);
    assert!(build.error.unwrap().contains("restart"));
}

#[tokio::test]
async fn a_service_stays_editable_after_its_app_is_uninstalled() {
    let h = harness().await;
    let app_id = h.connect().await;
    h.web_service(&app_id).await;
    let (status, _) = h
        .hook(
            "installation",
            "d-1",
            &json!({"action": "deleted", "installation": {"id": 5}}),
            WEBHOOK_SECRET,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = h
        .api(
            "PUT",
            "/projects/shop/services/web",
            Some(json!({"port": 8080, "env": {"LOG": "debug"}})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["source"]["repository"], "acme/web",
        "the source is kept"
    );
    // Building it now fails clearly.
    let (status, body) = h
        .api("POST", "/projects/shop/services/web/builds", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("installation"),
        "{body}"
    );
}
