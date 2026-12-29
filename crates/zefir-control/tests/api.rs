//! HTTP API tests through `tower::ServiceExt::oneshot`, with in-memory SQLite, the
//! real cipher and a fake agent.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use futures_util::StreamExt as _;
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository, SqliteDeploymentRepository,
    SqliteDomainRepository, SqliteNodeRepository, SqliteProjectRepository, SqliteReleaseRepository,
    SqliteSecretRepository, SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_agent::{AgentError, DeployRequest, ServiceDefinition};
use zefir_control::agent::{LogLines, NodeAgent};
use zefir_control::app::{ControlOptions, ControlPlane, LocalAgent, NewToken, Repositories};
use zefir_control::http::router;
use zefir_control::webhook::sign;
use zefir_domain::ports::{
    DeploymentRepository, LogLine, LogOptions, LogStream, ManualClock, ReleaseRepository,
    RuntimeError,
};
use zefir_domain::{Deployment, DeploymentStatus, Hostname, NodeName, Scope, Timestamp};

const NOW: i64 = 1_800_000_000;

/// Completes deployments instantly (once allowed by `gate`), like a deployer whose
/// every step succeeds, and records what it was asked to do.
struct FakeAgent {
    deployments: Arc<SqliteDeploymentRepository>,
    releases: Arc<SqliteReleaseRepository>,
    requests: Mutex<Vec<DeployRequest>>,
    calls: Mutex<Vec<String>>,
    gate: Semaphore,
    /// Images whose deployments fail (rolled back).
    failing: Mutex<BTreeSet<String>>,
    /// Output returned by `logs` (a line `!fail` fails the stream); with
    /// `follow`, the stream then stays open until dropped.
    log_lines: Mutex<Vec<LogLine>>,
    log_requests: Mutex<Vec<LogOptions>>,
    /// Log streams not dropped yet.
    open_logs: Arc<AtomicUsize>,
}

/// Counts a live log stream until dropped.
struct OpenLog(Arc<AtomicUsize>);

impl OpenLog {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(Arc::clone(count))
    }
}

impl Drop for OpenLog {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn log_line(message: &str, at: i64) -> LogLine {
    LogLine {
        stream: if message.starts_with("err") {
            LogStream::Stderr
        } else {
            LogStream::Stdout
        },
        message: message.to_owned(),
        at: Some(Timestamp::from_millis(at)),
    }
}

#[async_trait]
impl NodeAgent for FakeAgent {
    fn supports_path_routing(&self) -> bool {
        true
    }
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        self.requests.lock().unwrap().push(request.clone());
        self.gate.acquire().await.unwrap().forget();
        let mut deployment = request.deployment;
        let at = Timestamp::from_millis(NOW * 1_000);
        if self
            .failing
            .lock()
            .unwrap()
            .contains(request.release.image.as_str())
        {
            for status in [
                DeploymentStatus::Pulling,
                DeploymentStatus::RollingBack,
                DeploymentStatus::Failed,
            ] {
                deployment.transition(status, at, None).unwrap();
            }
            self.deployments.update(&deployment).await.unwrap();
            return Ok(deployment);
        }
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

    async fn start(&self, d: ServiceDefinition) -> Result<(), AgentError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("start {}", d.service.name));
        Ok(())
    }

    async fn stop(&self, d: ServiceDefinition) -> Result<(), AgentError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("stop {}", d.service.name));
        Ok(())
    }

    async fn restart(&self, d: ServiceDefinition) -> Result<(), AgentError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("restart {}", d.service.name));
        Ok(())
    }

    async fn remove(&self, d: ServiceDefinition) -> Result<(), AgentError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("remove {}", d.service.name));
        Ok(())
    }

    async fn logs(
        &self,
        d: ServiceDefinition,
        options: LogOptions,
    ) -> Result<LogLines, AgentError> {
        if self
            .releases
            .list_deployed(d.service.id, 1)
            .await
            .unwrap()
            .is_empty()
        {
            return Err(AgentError::NotDeployed(d.service.name.to_string()));
        }
        self.log_requests.lock().unwrap().push(options);
        let open = OpenLog::new(&self.open_logs);
        let lines = self.log_lines.lock().unwrap().clone();
        let existing = futures_util::stream::iter(lines).map(|line| {
            if line.message == "!fail" {
                Err(AgentError::Runtime(RuntimeError::Other("boom".to_owned())))
            } else {
                Ok(line)
            }
        });
        let rest = futures_util::stream::once(async move {
            if options.follow {
                std::future::pending::<()>().await;
            }
            drop(open);
        })
        .filter_map(|()| async { None });
        Ok(existing.chain(rest).boxed())
    }

    async fn sync_route(&self, d: ServiceDefinition) -> Result<(), AgentError> {
        self.calls.lock().unwrap().push(format!(
            "route {} {:?}",
            d.service.name,
            d.domains
                .iter()
                .map(|x| x.hostname.to_string())
                .collect::<Vec<_>>()
        ));
        Ok(())
    }
}

struct Harness {
    app: Arc<ControlPlane>,
    pool: sqlx::SqlitePool,
    repos: Repositories,
    router: Router,
    clock: Arc<ManualClock>,
    agent: Arc<FakeAgent>,
    token: String,
    shutdown: CancellationToken,
}

async fn harness_with(with_agent: bool) -> Harness {
    harness_with_options(with_agent, ControlOptions::default()).await
}

async fn harness_with_options(with_agent: bool, options: ControlOptions) -> Harness {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let deployments = Arc::new(SqliteDeploymentRepository::new(pool.clone()));
    let releases = Arc::new(SqliteReleaseRepository::new(pool.clone()));
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        registries: Arc::new(
            zefir_adapters::sqlite::SqliteRegistryCredentialRepository::new(pool.clone()),
        ),
        releases: releases.clone(),
        deployments: deployments.clone(),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
        nodes: Arc::new(SqliteNodeRepository::new(pool.clone())),
    };
    let shared = repos.clone();
    let agent = Arc::new(FakeAgent {
        deployments,
        releases,
        requests: Mutex::default(),
        calls: Mutex::default(),
        gate: Semaphore::new(1_000),
        failing: Mutex::default(),
        log_lines: Mutex::default(),
        log_requests: Mutex::default(),
        open_logs: Arc::default(),
    });
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW * 1_000)));
    let shutdown = CancellationToken::new();
    let app = Arc::new(
        ControlPlane::new(
            repos,
            Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
            Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
            clock.clone(),
            options,
        )
        .with_shutdown(shutdown.clone()),
    );
    if with_agent {
        app.start_fleet(Some(LocalAgent {
            name: NodeName::new("local").unwrap(),
            agent: agent.clone(),
        }))
        .await
        .unwrap();
    }
    let (_, token) = app.create_token(NewToken::admin("tests")).await.unwrap();
    Harness {
        router: router(app.clone()),
        app,
        pool,
        repos: shared,
        clock,
        agent,
        token: token.to_string(),
        shutdown,
    }
}

async fn harness() -> Harness {
    harness_with(true).await
}

impl Harness {
    async fn call(
        &self,
        method: &str,
        uri: &str,
        body: Option<Value>,
        token: Option<&str>,
    ) -> (StatusCode, Value, String) {
        let mut request = Request::builder().method(method).uri(uri);
        if let Some(token) = token {
            request = request.header(header::AUTHORIZATION, format!("Bearer {token}"));
        }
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
        let text = String::from_utf8_lossy(&bytes).into_owned();
        let json = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        (status, json, text)
    }

    async fn api(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let (status, json, _) = self
            .call(method, &format!("/api/v1{uri}"), body, Some(&self.token))
            .await;
        (status, json)
    }

    async fn hook(
        &self,
        path: &str,
        body: &str,
        timestamp: Option<String>,
        signature: Option<String>,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/hooks/deploy/{path}"))
            .header(header::CONTENT_TYPE, "application/json");
        if let Some(ts) = timestamp {
            request = request.header("X-Zefir-Timestamp", ts);
        }
        if let Some(sig) = signature {
            request = request.header("X-Zefir-Signature", sig);
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(Body::from(body.to_owned())).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Creates project `shop` with a public `api` service on `api.shop.test`.
    async fn shop(&self) {
        let (status, _) = self
            .api("POST", "/projects", Some(json!({ "name": "shop" })))
            .await;
        assert_eq!(status, StatusCode::CREATED);
        let (status, body) = self
            .api(
                "POST",
                "/projects/shop/services",
                Some(json!({
                    "name": "api",
                    "image": "ghcr.io/acme/api:1",
                    "port": 8080,
                    "env": { "RUST_LOG": "info" },
                    "probe": { "kind": "http", "path": "/healthz" },
                    "domains": ["api.shop.test"],
                })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
    }

    /// A token holding only `scope`.
    async fn token_with(&self, scope: Scope) -> String {
        let (_, token) = self
            .app
            .create_token(NewToken {
                scopes: BTreeSet::from([scope]),
                ..NewToken::admin(format!("{scope}-token"))
            })
            .await
            .unwrap();
        token.to_string()
    }

    /// Deploys `api` and waits for the deployment to finish.
    async fn deployed(&self) {
        let (status, body) = self
            .api(
                "POST",
                "/projects/shop/services/api/deployments",
                Some(json!({ "image": "ghcr.io/acme/api:2" })),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        self.app.shutdown().await;
    }

    /// Sends a GET with the admin token and returns the response, its body
    /// unread.
    async fn get_stream(&self, uri: &str) -> axum::response::Response {
        let request = Request::builder()
            .uri(format!("/api/v1{uri}"))
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .body(Body::empty())
            .unwrap();
        self.router.clone().oneshot(request).await.unwrap()
    }

    async fn webhook_secret(&self) -> String {
        let (status, body) = self
            .api("POST", "/projects/shop/services/api/webhook-secret", None)
            .await;
        assert_eq!(status, StatusCode::OK);
        body["secret"].as_str().unwrap().to_owned()
    }
}

#[tokio::test]
async fn healthz_needs_no_token_and_everything_else_does() {
    let h = harness().await;
    let (status, _, text) = h.call("GET", "/healthz", None, None).await;
    assert_eq!((status, text.as_str()), (StatusCode::OK, "ok"));

    for token in [None, Some("zft_wrong"), Some("")] {
        let (status, body, _) = h.call("GET", "/api/v1/projects", None, token).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{token:?}");
        assert_eq!(body, json!({ "error": "unauthorized" }));
    }
    let (status, _) = h.api("GET", "/projects", None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn the_node_installer_is_served_without_a_token() {
    let h = harness().await;
    let request = Request::builder()
        .uri("/install.sh")
        .body(Body::empty())
        .unwrap();
    let response = h.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let headers = response.headers();
    assert_eq!(headers[header::CONTENT_TYPE], "text/plain; charset=utf-8");
    assert_eq!(headers[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(headers[header::CACHE_CONTROL], "no-cache");
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(bytes, zefir_control::http::INSTALL_SCRIPT.as_bytes());
    assert!(bytes.starts_with(b"#!/bin/sh\n"));
}

#[tokio::test]
async fn the_dashboard_is_served_outside_the_api() {
    let h = harness().await;
    let (status, body, _) = h.call("GET", "/api/v1/no-such-route", None, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body, json!({ "error": "not found" }));

    // Built or not (`web/build` is optional), dashboard pages are HTML with a CSP.
    let request = Request::builder()
        .uri("/projects/shop")
        .body(Body::empty())
        .unwrap();
    let response = h.router.clone().oneshot(request).await.unwrap();
    assert!(
        matches!(
            response.status(),
            StatusCode::OK | StatusCode::SERVICE_UNAVAILABLE
        ),
        "{}",
        response.status()
    );
    let headers = response.headers();
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/html")
    );
    assert!(
        headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
}

#[tokio::test]
async fn expired_tokens_are_rejected() {
    let h = harness().await;
    let (_, token) = h
        .app
        .create_token(NewToken {
            ttl: Some(Duration::from_secs(60)),
            ..NewToken::admin("short")
        })
        .await
        .unwrap();
    let (status, _, _) = h.call("GET", "/api/v1/projects", None, Some(&token)).await;
    assert_eq!(status, StatusCode::OK);
    h.clock.advance(Duration::from_secs(61));
    let (status, _, _) = h.call("GET", "/api/v1/projects", None, Some(&token)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn routes_require_their_scope() {
    let h = harness().await;
    h.shop().await;
    let read = h.token_with(Scope::Read).await;
    let deploy = h.token_with(Scope::Deploy).await;
    let svc = "/api/v1/projects/shop/services/api";
    let forbidden =
        |scope: &str| json!({ "error": format!("insufficient scope: {scope} required") });

    // Reads: every scope.
    for token in [&read, &deploy, &h.token] {
        for uri in [
            "/api/v1/projects".to_owned(),
            svc.to_owned(),
            format!("{svc}/secrets"),
            format!("{svc}/deployments"),
            "/api/v1/shedding/policy".to_owned(),
        ] {
            let (status, _, _) = h.call("GET", &uri, None, Some(token)).await;
            assert_ne!(status, StatusCode::FORBIDDEN, "{uri}");
            assert_ne!(status, StatusCode::UNAUTHORIZED, "{uri}");
        }
    }

    // Deploy actions: `deploy` and `admin`, not `read`.
    for (method, uri, body) in [
        (
            "POST",
            format!("{svc}/deployments"),
            Some(json!({ "image": "ghcr.io/acme/api:2" })),
        ),
        ("POST", format!("{svc}/restart"), None),
        ("POST", format!("{svc}/stop"), None),
        ("POST", format!("{svc}/start"), None),
        ("POST", format!("{svc}/rollback"), None),
    ] {
        let (status, body_out, _) = h.call(method, &uri, body.clone(), Some(&read)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}");
        assert_eq!(body_out, forbidden("deploy"));
        let (status, _, _) = h.call(method, &uri, body, Some(&deploy)).await;
        assert_ne!(status, StatusCode::FORBIDDEN, "{uri}");
    }

    // Admin actions: only `admin`.
    for (method, uri, body) in [
        (
            "POST",
            "/api/v1/projects".to_owned(),
            Some(json!({ "name": "blog" })),
        ),
        ("DELETE", "/api/v1/projects/shop".to_owned(), None),
        (
            "PUT",
            svc.to_owned(),
            Some(json!({ "name": "api", "image": "x:1" })),
        ),
        (
            "PUT",
            format!("{svc}/secrets/DB_URL"),
            Some(json!({ "value": "s3cr3t" })),
        ),
        ("DELETE", format!("{svc}/secrets/DB_URL"), None),
        ("POST", format!("{svc}/webhook-secret"), None),
        ("POST", "/api/v1/alert-channels".to_owned(), Some(json!({}))),
        ("PUT", "/api/v1/shedding/policy".to_owned(), Some(json!({}))),
        ("POST", "/api/v1/shedding/pause".to_owned(), None),
        ("GET", "/api/v1/templates".to_owned(), None),
        ("GET", "/api/v1/templates/postgresql".to_owned(), None),
        (
            "POST",
            "/api/v1/compose/preview".to_owned(),
            Some(compose_body()),
        ),
        (
            "POST",
            "/api/v1/compose/import".to_owned(),
            Some(compose_body()),
        ),
    ] {
        for token in [&read, &deploy] {
            let (status, body_out, _) = h.call(method, &uri, body.clone(), Some(token)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}");
            assert_eq!(body_out, forbidden("admin"));
        }
    }
    // Nothing was changed by the refused requests.
    let (status, _) = h.api("GET", "/projects/shop", None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = h.api("GET", "/projects/blog", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, secrets) = h
        .api("GET", "/projects/shop/services/api/secrets", None)
        .await;
    assert_eq!(secrets, json!([]));
    assert_eq!(
        h.agent.requests.lock().unwrap().len(),
        1,
        "only the deploy token deployed"
    );

    // A token without any scope is refused everywhere.
    let err = h
        .app
        .create_token(NewToken {
            scopes: BTreeSet::new(),
            ..NewToken::admin("none")
        })
        .await
        .unwrap_err();
    assert!(err.to_string().contains("at least one"), "{err}");
}

#[tokio::test]
async fn projects_and_services_crud() {
    let h = harness().await;
    h.shop().await;

    let (status, body) = h
        .api("POST", "/projects", Some(json!({ "name": "shop" })))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, _) = h
        .api("POST", "/projects", Some(json!({ "name": "Bad Name" })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = h.api("GET", "/projects/shop/services/api", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["port"], 8080);
    assert_eq!(body["domains"], json!(["api.shop.test"]));
    assert_eq!(
        body["env"],
        json!(["RUST_LOG"]),
        "env values are not returned"
    );
    assert_eq!(body["probe"]["path"], "/healthz");
    assert!(
        h.agent
            .calls
            .lock()
            .unwrap()
            .contains(&r#"route api ["api.shop.test"]"#.to_owned()),
        "creating a routed service publishes its (503) route"
    );

    // Full replacement: new domains, internal db rejected with domains.
    let (status, body) = h
        .api(
            "PUT",
            "/projects/shop/services/api",
            Some(json!({
                "image": "ghcr.io/acme/api:2",
                "port": 8080,
                "domains": ["www.shop.test", "api.shop.test"],
                "migrate_cmd": ["./migrate", "up"],
                "command": ["serve", "--port", "8080"],
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["domains"], json!(["api.shop.test", "www.shop.test"]));
    assert_eq!(body["migrate_cmd"], json!(["./migrate", "up"]));
    assert_eq!(body["command"], json!(["serve", "--port", "8080"]));

    // An absent command keeps the current one; `[]` removes it.
    let replace = |command: Option<Value>| {
        let mut body = json!({
            "image": "ghcr.io/acme/api:2",
            "port": 8080,
            "domains": ["www.shop.test", "api.shop.test"],
        });
        if let Some(command) = command {
            body["command"] = command;
        }
        body
    };
    let (_, body) = h
        .api("PUT", "/projects/shop/services/api", Some(replace(None)))
        .await;
    assert_eq!(body["command"], json!(["serve", "--port", "8080"]));
    let (_, body) = h
        .api(
            "PUT",
            "/projects/shop/services/api",
            Some(replace(Some(json!([])))),
        )
        .await;
    assert_eq!(body["command"], Value::Null);

    // A whole command line typed as the program is refused, with a hint.
    for field in ["migrate_cmd", "command"] {
        let mut input = replace(None);
        input[field] = json!(["npm run migrations:run:prod"]);
        let (status, body) = h
            .api("PUT", "/projects/shop/services/api", Some(input))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{field}: {body}");
        let message = body.to_string();
        assert!(message.contains("contains whitespace"), "{message}");
        assert!(message.contains(r#"\"npm\", \"run\""#), "{message}");
    }

    let (status, body) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({ "name": "db", "image": "postgres:16", "domains": ["db.shop.test"] })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, _) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({ "name": "db", "image": "postgres:16" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, body) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({ "name": "web", "image": "web:1", "port": 80, "domains": ["api.shop.test"] })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "hostnames are unique: {body}");
    let (status, _) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({ "name": "x", "image": "x", "unknown": 1 })),
        )
        .await;
    assert!(status.is_client_error());

    let (status, body) = h.api("GET", "/projects/shop/services", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.as_array().unwrap().len(), 2);

    let (status, _) = h.api("DELETE", "/projects/shop/services/db", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = h.api("GET", "/projects/shop/services/db", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = h.api("DELETE", "/projects/shop", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(
        h.agent
            .calls
            .lock()
            .unwrap()
            .contains(&"remove api".to_owned())
    );
    let (status, _) = h.api("GET", "/projects/shop", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn projects_have_an_editable_display_name() {
    let h = harness().await;
    let (status, body) = h
        .api(
            "POST",
            "/projects",
            Some(json!({ "name": "blog", "display_name": "  Company Blog  " })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], "blog");
    assert_eq!(body["display_name"], "Company Blog", "stored trimmed");

    let (status, body) = h
        .api("POST", "/projects", Some(json!({ "name": "shop" })))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["display_name"], Value::Null);

    // Renaming changes the label only: the slug (and every URL) stays.
    let (status, body) = h
        .api(
            "PATCH",
            "/projects/shop",
            Some(json!({ "display_name": "Tienda en línea" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["name"], "shop");
    assert_eq!(body["display_name"], "Tienda en línea");
    let (_, body) = h.api("GET", "/projects/shop", None).await;
    assert_eq!(body["display_name"], "Tienda en línea");

    // An empty body keeps it; invalid names are refused.
    let (status, body) = h.api("PATCH", "/projects/shop", Some(json!({}))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["display_name"], "Tienda en línea");
    for bad in [json!("   "), json!("a\nb"), json!("x".repeat(65))] {
        let (status, body) = h
            .api(
                "PATCH",
                "/projects/shop",
                Some(json!({ "display_name": bad })),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let (status, _) = h
        .api("PATCH", "/projects/shop", Some(json!({ "name": "other" })))
        .await;
    assert!(status.is_client_error(), "the slug cannot be renamed");

    // `null` clears it.
    let (status, body) = h
        .api(
            "PATCH",
            "/projects/shop",
            Some(json!({ "display_name": null })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["display_name"], Value::Null);

    let (status, _) = h
        .api(
            "PATCH",
            "/projects/nope",
            Some(json!({ "display_name": "X" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Audited; read-only tokens cannot rename.
    let (_, audit) = h.api("GET", "/audit", None).await;
    assert!(
        audit
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "project.update" && e["target"] == "/api/v1/projects/shop"),
        "{audit}"
    );
    let read = h.token_with(Scope::Read).await;
    let (status, _, _) = h
        .call(
            "PATCH",
            "/api/v1/projects/shop",
            Some(json!({ "display_name": "X" })),
            Some(&read),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn the_dashboard_domain_is_never_a_service_domain() {
    let dashboard = Hostname::new("zefir.shop.test").unwrap();
    let h = harness_with_options(
        true,
        ControlOptions {
            dashboard_host: Some(dashboard.clone()),
            ..ControlOptions::default()
        },
    )
    .await;
    h.shop().await;
    let web =
        json!({ "name": "web", "image": "web:1", "port": 80, "domains": ["zefir.shop.test"] });
    let (status, body) = h.api("POST", "/projects/shop/services", Some(web)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("Zefir dashboard"),
        "{body}"
    );
    let api = json!({ "image": "ghcr.io/acme/api:1", "port": 8080, "domains": ["api.shop.test", "zefir.shop.test"] });
    let (status, body) = h.api("PUT", "/projects/shop/services/api", Some(api)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(
        h.app.services_on_dashboard_host().await.unwrap(),
        Vec::<String>::new()
    );

    // Nor any path of it.
    let api =
        json!({ "image": "ghcr.io/acme/api:1", "port": 8080, "domains": ["zefir.shop.test/api"] });
    let (status, body) = h.api("PUT", "/projects/shop/services/api", Some(api)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    // A service that already had the domain (published later) is reported,
    // so the Control Plane refuses to start.
    let before = harness().await;
    before.shop().await;
    let api = json!({ "image": "ghcr.io/acme/api:1", "port": 8080, "domains": ["zefir.shop.test/api", "zefir.shop.test/b"] });
    let (status, body) = before
        .api("PUT", "/projects/shop/services/api", Some(api))
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let published = ControlPlane::new(
        before.repos.clone(),
        Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
        Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
        before.clock.clone(),
        ControlOptions {
            dashboard_host: Some(dashboard),
            ..ControlOptions::default()
        },
    );
    assert_eq!(
        published.services_on_dashboard_host().await.unwrap(),
        ["shop/api"]
    );
}

#[tokio::test]
async fn services_share_a_hostname_by_path() {
    let h = harness().await;
    h.shop().await;
    let save = async |name: &str, domains: Value| {
        let body = json!({ "image": "a:1", "port": 80, "domains": domains });
        let path = format!("/projects/shop/services/{name}");
        h.api("PUT", &path, Some(body)).await
    };
    let web = json!({ "name": "web", "image": "web:1", "port": 80, "domains": ["site.shop.test"] });
    let (status, body) = h.api("POST", "/projects/shop/services", Some(web)).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    // Normalized, and two spellings of a domain are one.
    let spellings = json!([
        "Site.shop.test/API/",
        "site.shop.test/api",
        "b.shop.test/",
        "b.shop.test"
    ]);
    let (status, body) = save("api", spellings).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["domains"],
        json!(["b.shop.test", "site.shop.test/api"])
    );
    let (_, body) = h.api("GET", "/projects/shop/services/api", None).await;
    assert_eq!(
        body["domains"],
        json!(["b.shop.test", "site.shop.test/api"])
    );

    // The host is taken once, and so is each path; the answer names the owner.
    for (name, domain, owner) in [
        ("api", "site.shop.test", "shop/web"),
        ("web", "site.shop.test/api", "shop/api"),
    ] {
        let (status, body) = save(name, json!([domain])).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        let error = body["error"].as_str().unwrap();
        assert!(error.contains(&format!("`{domain}`")), "{error}");
        assert!(error.contains(&format!("`{owner}`")), "{error}");
    }
    for invalid in [
        "site.shop.test/a*",
        "site.shop.test//a",
        "site.shop.test/a?b",
        "/api",
    ] {
        let (status, body) = save("web", json!([invalid])).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}: {body}");
    }
    // A refusal changes nothing.
    let (_, body) = h.api("GET", "/projects/shop/services/web", None).await;
    assert_eq!(body["domains"], json!(["site.shop.test"]));

    // Longer paths of the same host, and dropping one keeps the others.
    let (status, body) = save("web", json!(["site.shop.test", "site.shop.test/api/v2"])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = save("web", json!(["site.shop.test/api/v2"])).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["domains"], json!(["site.shop.test/api/v2"]));

    // Templates take a hostname only.
    let (status, _) = h
        .api(
            "POST",
            "/templates/uptime-kuma/instantiate",
            Some(json!({ "project": "status", "domain": "site.shop.test/status" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn secrets_are_write_only() {
    let h = harness().await;
    h.shop().await;
    let (status, body) = h
        .api(
            "PUT",
            "/projects/shop/services/api/secrets/DATABASE_URL",
            Some(json!({ "value": "postgres://u:hunter2@db/app" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["value"], "********");
    let (status, _) = h
        .api(
            "PUT",
            "/projects/shop/secrets/SHARED",
            Some(json!({ "value": "hunter3" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body, text) = h
        .call(
            "GET",
            "/api/v1/projects/shop/services/api/secrets",
            None,
            Some(&h.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["key"], "DATABASE_URL");
    assert_eq!(body[0]["scope"], "service");
    assert!(!text.contains("hunter2"), "{text}");
    let (_, _, text) = h
        .call("GET", "/api/v1/projects/shop/secrets", None, Some(&h.token))
        .await;
    assert!(text.contains("SHARED") && !text.contains("hunter3"));

    let (status, _) = h
        .api(
            "PUT",
            "/projects/shop/services/api/secrets/not-valid",
            Some(json!({ "value": "x" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = h
        .api(
            "DELETE",
            "/projects/shop/services/api/secrets/DATABASE_URL",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = h
        .api(
            "DELETE",
            "/projects/shop/services/api/secrets/DATABASE_URL",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn deploys_are_queued_locked_and_reported() {
    let h = harness().await;
    h.shop().await;
    // Hold deployments in the agent until released.
    let held = h.agent.gate.acquire_many(1_000).await.unwrap();

    let (status, body) = h
        .api(
            "POST",
            "/projects/shop/services/api/deployments",
            Some(json!({ "image": "ghcr.io/acme/api:2" })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "queued");
    let id = body["deployment_id"].as_str().unwrap().to_owned();
    // The rollout: one deployment per node, the first one at the top level.
    let rollout = body["rollout"]["id"].as_str().unwrap().to_owned();
    assert_eq!(body["rollout"]["status"], "running");
    assert_eq!(
        body["rollout"]["url"],
        format!("/api/v1/rollouts/{rollout}")
    );
    assert_eq!(
        body["rollout"]["deployments"],
        json!([{
            "deployment_id": id,
            "node": "local",
            "status": "queued",
            "error": null,
            "url": format!("/api/v1/deployments/{id}"),
        }])
    );

    let (status, body) = h
        .api(
            "POST",
            "/projects/shop/services/api/deployments",
            Some(json!({ "image": "ghcr.io/acme/api:3" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "one deploy at a time: {body}");

    drop(held);
    h.app.shutdown().await;

    let (status, body) = h.api("GET", &format!("/deployments/{id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "succeeded");
    assert_eq!(body["trigger"], "manual");
    assert_eq!(body["image"], "ghcr.io/acme/api:2");
    let (status, events) = h
        .api("GET", &format!("/deployments/{id}/events"), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(events[0]["status"], "queued");
    assert_eq!(events[0]["output"], Value::Null, "no container output");

    let (_, list) = h
        .api(
            "GET",
            "/projects/shop/services/api/deployments?limit=5",
            None,
        )
        .await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["node"], "local", "listings name the node");
    let (_, recent) = h.api("GET", "/deployments?limit=5", None).await;
    assert_eq!(recent[0]["node"], "local");
    assert_eq!(recent[0]["service"]["name"], "api");
    let (_, service) = h.api("GET", "/projects/shop/services/api", None).await;
    assert_eq!(
        service["image"], "ghcr.io/acme/api:2",
        "the image is recorded"
    );

    let (status, _) = h.api("GET", "/deployments/not-an-id", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, body) = h.api("GET", &format!("/rollouts/{rollout}"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], rollout);
    assert_eq!(body["status"], "succeeded");
    assert_eq!(body["service"]["name"], "api");
    assert_eq!(body["image"], "ghcr.io/acme/api:2");
    assert_eq!(body["trigger"], "manual");
    assert!(body["finished_at"].is_i64(), "{body}");
    let deployments = body["deployments"].as_array().unwrap();
    assert_eq!(deployments.len(), 1);
    assert_eq!(deployments[0]["id"], id);
    assert_eq!(deployments[0]["node"], "local");
    assert_eq!(deployments[0]["rollout_id"], rollout);
    assert_eq!(deployments[0]["status"], "succeeded");
    let (_, body) = h.api("GET", &format!("/deployments/{id}"), None).await;
    assert_eq!(body["rollout_id"], rollout);
    assert!(body["node_id"].is_string(), "{body}");
    assert_eq!(body["node"], "local");

    let (status, _) = h
        .api(
            "GET",
            &format!("/rollouts/{}", zefir_domain::RolloutId::generate()),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = h.api("GET", "/rollouts/not-an-id", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn deploys_need_every_referenced_secret() {
    let h = harness().await;
    h.shop().await;
    let (status, _) = h
        .api(
            "PUT",
            "/projects/shop/services/api",
            Some(json!({ "image": "acme/api:1", "port": 8080, "secrets": ["DATABASE_URL"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let (status, body) = h
        .api(
            "POST",
            "/projects/shop/services/api/deployments",
            Some(json!({ "image": "acme/api:2" })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(body["error"].as_str().unwrap().contains("DATABASE_URL"));

    // A project-level secret satisfies the reference; the agent gets it sealed.
    h.api(
        "PUT",
        "/projects/shop/secrets/DATABASE_URL",
        Some(json!({ "value": "postgres://db" })),
    )
    .await;
    let (status, _) = h
        .api(
            "POST",
            "/projects/shop/services/api/deployments",
            Some(json!({ "image": "acme/api:2" })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    h.app.shutdown().await;
    let request = h.agent.requests.lock().unwrap().pop().unwrap();
    let secret = &request.definition.secrets[&"DATABASE_URL".parse().unwrap()];
    assert_eq!(secret.sealed.nonce.len(), 24, "sealed, not plaintext");
}

#[tokio::test]
async fn rollback_redeploys_the_previous_release() {
    let h = harness().await;
    h.shop().await;
    let (status, _) = h
        .api("POST", "/projects/shop/services/api/rollback", None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "nothing to roll back to");

    for version in ["1", "2"] {
        h.clock.advance(Duration::from_secs(1));
        let (status, _) = h
            .api(
                "POST",
                "/projects/shop/services/api/deployments",
                Some(json!({ "image": format!("acme/api:{version}") })),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED);
        h.app.shutdown().await;
    }
    let (_, releases) = h
        .api("GET", "/projects/shop/services/api/releases", None)
        .await;
    assert_eq!(releases.as_array().unwrap().len(), 2);

    let (status, body) = h
        .api("POST", "/projects/shop/services/api/rollback", None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    h.app.shutdown().await;
    let request = h.agent.requests.lock().unwrap().pop().unwrap();
    assert_eq!(request.release.image.as_str(), "acme/api:1");
    assert_eq!(request.deployment.trigger.as_str(), "rollback");

    let (status, _) = h
        .api(
            "POST",
            "/projects/shop/services/api/rollback",
            Some(json!({ "release_id": "01000000-0000-7000-8000-000000000000" })),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn start_stop_restart_go_through_the_agent() {
    let h = harness().await;
    h.shop().await;
    for action in ["stop", "start", "restart"] {
        let (status, _) = h
            .api(
                "POST",
                &format!("/projects/shop/services/api/{action}"),
                None,
            )
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT, "{action}");
    }
    let calls = h.agent.calls.lock().unwrap().clone();
    assert!(calls.ends_with(&[
        "stop api".to_owned(),
        "start api".to_owned(),
        "restart api".to_owned()
    ]));
}

#[tokio::test]
async fn without_an_agent_operations_are_unavailable() {
    let h = harness_with(false).await;
    h.shop().await;
    let (status, body) = h
        .api(
            "POST",
            "/projects/shop/services/api/deployments",
            Some(json!({ "image": "acme/api:2" })),
        )
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    let (status, _) = h
        .api("POST", "/projects/shop/services/api/stop", None)
        .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let (status, _) = h.api("GET", "/projects/shop/services/api/logs", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}

#[tokio::test]
async fn null_env_values_keep_the_current_value() {
    let h = harness().await;
    h.shop().await;
    let service = |env: Value| json!({ "image": "ghcr.io/acme/api:1", "port": 8080, "env": env });
    let (status, body) = h
        .api(
            "PUT",
            "/projects/shop/services/api",
            Some(service(json!({ "RUST_LOG": null, "MODE": "prod" }))),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["env"], json!(["MODE", "RUST_LOG"]));

    // A null without a current value is refused, on update and creation.
    let (status, body) = h
        .api(
            "PUT",
            "/projects/shop/services/api",
            Some(service(json!({ "UNKNOWN": null }))),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("UNKNOWN"),
        "{body}"
    );
    let (status, _) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({ "name": "web", "image": "web:1", "env": { "A": null } })),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // The kept and new values reach the agent at the next deployment.
    h.deployed().await;
    let requests = h.agent.requests.lock().unwrap();
    let env: Vec<(String, String)> = requests[0]
        .definition
        .service
        .env
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_owned()))
        .collect();
    assert_eq!(
        env,
        [
            ("MODE".to_owned(), "prod".to_owned()),
            ("RUST_LOG".to_owned(), "info".to_owned())
        ]
    );
}

#[tokio::test]
async fn volumes_are_part_of_the_service_api() {
    let h = harness().await;
    h.shop().await;
    let (_, body) = h.api("GET", "/projects/shop/services/api", None).await;
    assert_eq!(body["volumes"], json!([]));
    let service = |volumes: Option<Value>| {
        let mut body = json!({ "image": "ghcr.io/acme/api:1", "port": 8080 });
        if let Some(volumes) = volumes {
            body["volumes"] = volumes;
        }
        body
    };
    let put = |body: Value| h.api("PUT", "/projects/shop/services/api", Some(body));

    let volumes = json!([
        { "source": "pgdata", "target": "/var/lib/data" },
        { "source": "/srv/acme/uploads", "target": "/app/uploads", "read_only": true },
        { "source": "/etc/localtime", "target": "/etc/localtime", "read_only": true }
    ]);
    let (status, body) = put(service(Some(volumes))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let expected = json!([
        { "source": "pgdata", "target": "/var/lib/data", "read_only": false },
        { "source": "/srv/acme/uploads", "target": "/app/uploads", "read_only": true },
        { "source": "/etc/localtime", "target": "/etc/localtime", "read_only": true }
    ]);
    assert_eq!(body["volumes"], expected);
    let (_, body) = h.api("GET", "/projects/shop/services/api", None).await;
    assert_eq!(body["volumes"], expected);

    // Absent (or `null`) keeps the volumes, `[]` removes them.
    let (_, body) = put(service(None)).await;
    assert_eq!(body["volumes"], expected);
    let (_, body) = put(service(Some(Value::Null))).await;
    assert_eq!(body["volumes"], expected);
    let (_, body) = put(service(Some(json!([])))).await;
    assert_eq!(body["volumes"], json!([]));

    for bad in [
        json!([{ "source": "/var/run/docker.sock", "target": "/var/run/docker.sock" }]),
        json!([{ "source": "/run/zefir", "target": "/caddy", "read_only": true }]),
        json!([{ "source": "/", "target": "/host", "read_only": true }]),
        json!([{ "source": "/etc/ssl", "target": "/etc/ssl" }]),
        json!([{ "source": "./data", "target": "/data" }]),
        json!([{ "source": "/srv/../etc", "target": "/data" }]),
        json!([{ "source": "data", "target": "data" }]),
        json!([{ "source": "data", "target": "/" }]),
        json!([{ "source": "a", "target": "/data" }]),
        json!([
            { "source": "one", "target": "/data" },
            { "source": "two", "target": "/data" }
        ]),
    ] {
        let (status, body) = put(service(Some(bad.clone()))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let unknown_field = json!([{ "source": "data", "target": "/data", "kind": "volume" }]);
    let (status, _) = put(service(Some(unknown_field))).await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    let (_, body) = h.api("GET", "/projects/shop/services/api", None).await;
    assert_eq!(body["volumes"], json!([]), "refused bodies change nothing");

    let (status, body) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({
                "name": "db",
                "image": "postgres:17",
                "volumes": [{ "source": "shop-pgdata", "target": "/var/lib/postgresql/data" }]
            })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(
        body["volumes"],
        json!([{ "source": "shop-pgdata", "target": "/var/lib/postgresql/data", "read_only": false }])
    );
}

#[tokio::test]
async fn deploy_strategies_are_part_of_the_service_api() {
    let h = harness().await;
    h.shop().await;
    let (_, body) = h.api("GET", "/projects/shop/services/api", None).await;
    assert_eq!(body["deploy_strategy"], "blue-green");
    let service = |strategy: Option<Value>| {
        let mut body = json!({ "image": "ghcr.io/acme/api:1", "port": 8080 });
        if let Some(strategy) = strategy {
            body["deploy_strategy"] = strategy;
        }
        body
    };
    let put = |body: Value| h.api("PUT", "/projects/shop/services/api", Some(body));

    let (status, body) = put(service(Some(json!("stop-first")))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["deploy_strategy"], "stop-first");
    // Absent (or `null`) keeps the strategy.
    let (_, body) = put(service(None)).await;
    assert_eq!(body["deploy_strategy"], "stop-first");
    let (_, body) = put(service(Some(Value::Null))).await;
    assert_eq!(body["deploy_strategy"], "stop-first");
    let (status, body) = put(service(Some(json!("recreate")))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (_, body) = put(service(Some(json!("blue-green")))).await;
    assert_eq!(body["deploy_strategy"], "blue-green");

    let (status, body) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({ "name": "db", "image": "postgres:17", "deploy_strategy": "stop-first" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["deploy_strategy"], "stop-first");
}

#[tokio::test]
async fn placements_are_part_of_the_service_api() {
    let h = harness().await;
    h.shop().await;
    let (_, body) = h.api("GET", "/projects/shop/services/api", None).await;
    assert_eq!(body["placement"], Value::Null);
    let service = |placement: Option<Value>| {
        let mut body = json!({ "image": "ghcr.io/acme/api:1", "port": 8080 });
        if let Some(placement) = placement {
            body["placement"] = placement;
        }
        body
    };
    let put = |body: Value| h.api("PUT", "/projects/shop/services/api", Some(body));

    // A tag no node carries: the service is unplaceable until a node has it.
    let (status, body) = put(service(Some(json!("tags:prod,eu")))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["placement"], "tags:eu,prod");
    let (status, body) = h
        .api(
            "POST",
            "/projects/shop/services/api/deployments",
            Some(json!({ "image": "ghcr.io/acme/api:2" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"].as_str().unwrap().contains("tags:eu,prod"),
        "{body}"
    );
    let (status, _) = h
        .api("POST", "/projects/shop/services/api/stop", None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Tagging the local node places the service there.
    let (status, body) = h
        .api(
            "PUT",
            "/nodes/local/tags",
            Some(json!({ "tags": ["prod", "eu", "prod"] })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tags"], json!(["eu", "prod"]));
    assert_eq!(body["local"], true);
    h.deployed().await;

    // Absent keeps the placement, `null` removes it.
    let (_, body) = put(service(None)).await;
    assert_eq!(body["placement"], "tags:eu,prod");
    let (_, body) = put(service(Some(Value::Null))).await;
    assert_eq!(body["placement"], Value::Null);
    let (status, body) = put(service(Some(json!("node:local")))).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["placement"], "node:local");

    for bad in ["local", "node:", "tags:", "tags:Prod", "zone:eu"] {
        let (status, body) = put(service(Some(json!(bad)))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {body}");
    }
    let (status, body) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({ "name": "web", "image": "web:1", "placement": "node:ghost" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["placement"], "node:ghost");
    let (status, body) = h
        .api("POST", "/projects/shop/services/web/start", None)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().unwrap().contains("ghost"), "{body}");

    // A service placed by tag leaves the node that loses the tag.
    put(service(Some(json!("tags:prod")))).await;
    h.agent.calls.lock().unwrap().clear();
    let (status, _) = h
        .api("PUT", "/nodes/local/tags", Some(json!({ "tags": [] })))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(*h.agent.calls.lock().unwrap(), ["remove api"]);
}

#[tokio::test]
async fn node_tags_are_validated() {
    let h = harness().await;
    let (status, _) = h
        .api("PUT", "/nodes/ghost/tags", Some(json!({ "tags": [] })))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = h
        .api("PUT", "/nodes/local/tags", Some(json!({ "tags": ["Bad"] })))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = h
        .api("PUT", "/nodes/local/tags", Some(json!({ "labels": [] })))
        .await;
    assert!(status.is_client_error(), "{status}");
    let token = h.token_with(Scope::Deploy).await;
    let (status, _, _) = h
        .call(
            "PUT",
            "/api/v1/nodes/local/tags",
            Some(json!({ "tags": [] })),
            Some(&token),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (_, audit) = h.api("GET", "/audit", None).await;
    assert!(
        audit
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["action"] == "node.tags_set"),
        "{audit}"
    );
}

#[tokio::test]
async fn recent_deployments_span_every_service() {
    let h = harness().await;
    h.shop().await;
    let (status, _) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({ "name": "worker", "image": "ghcr.io/acme/worker:1" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (_, empty) = h.api("GET", "/deployments", None).await;
    assert_eq!(empty, json!([]));

    h.deployed().await;
    h.clock.advance(Duration::from_secs(1));
    let (status, _) = h
        .api(
            "POST",
            "/projects/shop/services/worker/deployments",
            Some(json!({ "image": "ghcr.io/acme/worker:2" })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    h.app.shutdown().await;

    let read = h.token_with(Scope::Read).await;
    let (status, list, _) = h
        .call("GET", "/api/v1/deployments", None, Some(&read))
        .await;
    assert_eq!(status, StatusCode::OK);
    let names: Vec<_> = list
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["service"]["project"].clone(),
                d["service"]["name"].clone(),
            )
        })
        .collect();
    assert_eq!(
        names,
        [
            (json!("shop"), json!("worker")),
            (json!("shop"), json!("api"))
        ],
        "newest first"
    );
    assert_eq!(list[0]["status"], "succeeded");
    assert_eq!(list[0]["service"]["id"], list[0]["service_id"]);

    let (_, list) = h.api("GET", "/deployments?limit=1", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    // Per-service listings do not repeat the service.
    let (_, list) = h
        .api("GET", "/projects/shop/services/api/deployments", None)
        .await;
    assert!(list[0].get("service").is_none(), "{list}");

    // Deployments go away with their service.
    let (status, _) = h
        .api("DELETE", "/projects/shop/services/worker", None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, list) = h.api("GET", "/deployments", None).await;
    assert_eq!(list.as_array().unwrap().len(), 1);
}

/// The `(event, data)` pairs of a complete SSE body.
fn sse_events(text: &str) -> Vec<(String, Value)> {
    text.split("\n\n")
        .filter_map(|block| {
            let mut event = None;
            let mut data = None;
            for line in block.lines() {
                if let Some(name) = line.strip_prefix("event: ") {
                    event = Some(name.to_owned());
                } else if let Some(json) = line.strip_prefix("data: ") {
                    data = Some(serde_json::from_str(json).unwrap());
                }
            }
            Some((event?, data?))
        })
        .collect()
}

#[tokio::test]
async fn service_logs_stream_as_server_sent_events() {
    let h = harness().await;
    h.shop().await;
    let logs = "/api/v1/projects/shop/services/api/logs";
    let (status, body, _) = h.call("GET", logs, None, Some(&h.token)).await;
    assert_eq!(status, StatusCode::CONFLICT, "never deployed: {body}");
    let (status, _, _) = h
        .call(
            "GET",
            "/api/v1/projects/shop/services/nope/logs",
            None,
            Some(&h.token),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    h.deployed().await;
    let long = "x".repeat(20 * 1024);
    *h.agent.log_lines.lock().unwrap() = vec![
        log_line("listening on :8080", 1_000),
        log_line("error: slow query", 2_000),
        log_line(&long, 3_000),
    ];
    let read = h.token_with(Scope::Read).await;
    let response = h
        .router
        .clone()
        .oneshot(
            Request::builder()
                .uri(format!("{logs}?tail=5&since=1500"))
                .header(header::AUTHORIZATION, format!("Bearer {read}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let events = sse_events(&String::from_utf8_lossy(&bytes));
    assert_eq!(events.len(), 4, "{events:?}");
    assert_eq!(
        events[0],
        (
            "log".to_owned(),
            json!({
                "node": "local",
                "stream": "stdout",
                "line": "listening on :8080",
                "at": 1_000,
            })
        )
    );
    assert_eq!(events[1].1["stream"], "stderr");
    let truncated = events[2].1["line"].as_str().unwrap();
    assert_eq!(truncated, format!("{}…", "x".repeat(16 * 1024)));
    assert_eq!(events[3], ("end".to_owned(), json!({ "reason": "eof" })));
    assert_eq!(
        *h.agent.log_requests.lock().unwrap(),
        [LogOptions {
            follow: false,
            tail: Some(5),
            since: Some(Timestamp::from_millis(1_500)),
        }]
    );

    // Defaults, and a failing stream ends with an `error` event.
    h.agent.log_requests.lock().unwrap().clear();
    *h.agent.log_lines.lock().unwrap() = vec![log_line("one", 1), log_line("!fail", 2)];
    let (status, _, text) = h.call("GET", logs, None, Some(&h.token)).await;
    assert_eq!(status, StatusCode::OK);
    let events = sse_events(&text);
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(
        events[1],
        (
            "end".to_owned(),
            json!({ "reason": "error", "error": "internal error" })
        )
    );
    assert_eq!(
        *h.agent.log_requests.lock().unwrap(),
        [LogOptions {
            follow: false,
            tail: Some(200),
            since: None,
        }]
    );
    assert_eq!(h.agent.open_logs.load(Ordering::SeqCst), 0);

    for query in ["tail=10001", "since=-1", "follow=maybe", "other=1"] {
        let (status, _, _) = h
            .call("GET", &format!("{logs}?{query}"), None, Some(&h.token))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}");
    }
}

#[tokio::test]
async fn log_streams_are_bounded_and_released_on_disconnect() {
    let h = harness().await;
    h.shop().await;
    h.deployed().await;
    *h.agent.log_lines.lock().unwrap() = vec![log_line("hello", 1)];
    let uri = "/projects/shop/services/api/logs?follow=true";

    let mut streams = Vec::new();
    for _ in 0..32 {
        let response = h.get_stream(uri).await;
        assert_eq!(response.status(), StatusCode::OK);
        streams.push(response.into_body());
    }
    // A followed stream delivers its lines and stays open.
    let frame = streams[0].frame().await.unwrap().unwrap();
    let text = String::from_utf8_lossy(frame.data_ref().unwrap()).into_owned();
    assert!(text.starts_with("event: log\n"), "{text}");
    assert_eq!(h.agent.open_logs.load(Ordering::SeqCst), 32);

    let response = h.get_stream(uri).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);

    // A client disconnecting drops its stream (and the agent's) and frees its slot.
    drop(streams.pop());
    assert_eq!(h.agent.open_logs.load(Ordering::SeqCst), 31);
    let response = h.get_stream(uri).await;
    assert_eq!(response.status(), StatusCode::OK);
    drop(response);
    drop(streams);
    assert_eq!(h.agent.open_logs.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn log_streams_end_when_the_server_shuts_down() {
    let h = harness().await;
    h.shop().await;
    h.deployed().await;
    *h.agent.log_lines.lock().unwrap() = vec![log_line("hello", 1)];
    let mut body = h
        .get_stream("/projects/shop/services/api/logs?follow=true")
        .await
        .into_body();
    let frame = body.frame().await.unwrap().unwrap();
    assert!(String::from_utf8_lossy(frame.data_ref().unwrap()).starts_with("event: log\n"));

    h.shutdown.cancel();
    let frame = body.frame().await.unwrap().unwrap();
    let text = String::from_utf8_lossy(frame.data_ref().unwrap()).into_owned();
    assert_eq!(
        sse_events(&text),
        [("end".to_owned(), json!({ "reason": "eof" }))]
    );
    assert!(body.frame().await.is_none(), "the stream is closed");
    assert_eq!(h.agent.open_logs.load(Ordering::SeqCst), 0);
}

// --- Webhooks --------------------------------------------------------------------

const PAYLOAD: &str = r#"{"image":"ghcr.io/acme/api:sha-abc123"}"#;

#[tokio::test]
async fn valid_webhooks_queue_a_deployment() {
    let h = harness().await;
    h.shop().await;
    let secret = h.webhook_secret().await;
    let signature = sign(secret.as_bytes(), NOW, PAYLOAD.as_bytes());

    let (status, body) = h
        .hook("shop/api", PAYLOAD, Some(NOW.to_string()), Some(signature))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "queued");
    assert!(
        body["url"]
            .as_str()
            .unwrap()
            .starts_with("/api/v1/deployments/")
    );

    h.app.shutdown().await;
    let request = h.agent.requests.lock().unwrap().pop().unwrap();
    assert_eq!(
        request.release.image.as_str(),
        "ghcr.io/acme/api:sha-abc123"
    );
    assert_eq!(request.deployment.trigger.as_str(), "webhook");

    let audit = h.app.audit_log(1, None).await.unwrap();
    assert_eq!(audit[0].action, "service.deploy");
    assert_eq!(audit[0].actor.kind, zefir_domain::ActorKind::Webhook);
    assert_eq!(audit[0].actor.name.as_deref(), Some("shop/api"));
    assert_eq!(audit[0].status, Some(202));
}

#[tokio::test]
async fn webhooks_with_bad_signatures_are_rejected() {
    let h = harness().await;
    h.shop().await;
    let secret = h.webhook_secret().await;
    let ts = Some(NOW.to_string());
    let cases = [
        (
            "wrong secret",
            sign(b"not the secret", NOW, PAYLOAD.as_bytes()),
        ),
        (
            "tampered body",
            sign(secret.as_bytes(), NOW, br#"{"image":"evil/miner"}"#),
        ),
        ("garbage", "sha256=nothex".to_owned()),
        ("wrong scheme", "sha1=abcdef".to_owned()),
    ];
    for (case, signature) in cases {
        let (status, body) = h
            .hook("shop/api", PAYLOAD, ts.clone(), Some(signature))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{case}");
        assert_eq!(body, json!({ "error": "unauthorized" }), "{case}");
    }
    let valid = sign(secret.as_bytes(), NOW, PAYLOAD.as_bytes());
    let (status, _) = h.hook("shop/api", PAYLOAD, None, Some(valid.clone())).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "missing timestamp");
    let (status, _) = h.hook("shop/api", PAYLOAD, ts.clone(), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "missing signature");
    // Unknown services look exactly like bad signatures.
    let (status, _) = h.hook("shop/nope", PAYLOAD, ts, Some(valid)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(h.agent.requests.lock().unwrap().len(), 0);
}

#[tokio::test]
async fn expired_webhooks_are_rejected() {
    let h = harness().await;
    h.shop().await;
    let secret = h.webhook_secret().await;
    for sent in [NOW - 301, NOW + 301] {
        let signature = sign(secret.as_bytes(), sent, PAYLOAD.as_bytes());
        let (status, _) = h
            .hook("shop/api", PAYLOAD, Some(sent.to_string()), Some(signature))
            .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{sent}");
    }
    // Still inside the 5-minute window.
    let sent = NOW - 299;
    let signature = sign(secret.as_bytes(), sent, PAYLOAD.as_bytes());
    let (status, _) = h
        .hook("shop/api", PAYLOAD, Some(sent.to_string()), Some(signature))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
}

#[tokio::test]
async fn replayed_webhooks_are_rejected() {
    let h = harness().await;
    h.shop().await;
    let secret = h.webhook_secret().await;
    let signature = sign(secret.as_bytes(), NOW, PAYLOAD.as_bytes());
    let send = || {
        h.hook(
            "shop/api",
            PAYLOAD,
            Some(NOW.to_string()),
            Some(signature.clone()),
        )
    };

    let (status, _) = send().await;
    assert_eq!(status, StatusCode::ACCEPTED);
    h.app.shutdown().await;
    let (status, _) = send().await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "replay");
    // Later, the window rejects it anyway.
    h.clock.advance(Duration::from_secs(600));
    let (status, _) = send().await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "expired replay");
    assert_eq!(h.agent.requests.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn rotating_the_webhook_secret_invalidates_the_old_one() {
    let h = harness().await;
    h.shop().await;
    let (status, _) = h
        .hook(
            "shop/api",
            PAYLOAD,
            Some(NOW.to_string()),
            Some(sign(b"anything", NOW, PAYLOAD.as_bytes())),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "no secret configured yet");

    let old = h.webhook_secret().await;
    let new = h.webhook_secret().await;
    assert_ne!(old, new);
    let (status, _) = h
        .hook(
            "shop/api",
            PAYLOAD,
            Some(NOW.to_string()),
            Some(sign(old.as_bytes(), NOW, PAYLOAD.as_bytes())),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // A validly signed but malformed payload is a client error, not a deploy.
    let body = r#"{"image":"has spaces"}"#;
    let (status, _) = h
        .hook(
            "shop/api",
            body,
            Some(NOW.to_string()),
            Some(sign(new.as_bytes(), NOW, body.as_bytes())),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn manual_deploy_and_rollback_targets_only_narrow() {
    let h = harness().await;
    h.shop().await;
    let deploy = |body: Value| {
        h.api(
            "POST",
            "/projects/shop/services/api/deployments",
            Some(body),
        )
    };

    // A node the service is not placed on selects nothing.
    let (status, body) =
        deploy(json!({ "image": "ghcr.io/acme/api:2", "targets": { "nodes": ["edge-9"] } })).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) =
        deploy(json!({ "image": "ghcr.io/acme/api:2", "targets": { "tags": ["Not A Tag"] } }))
            .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) =
        deploy(json!({ "image": "ghcr.io/acme/api:2", "targets": { "zones": ["eu"] } })).await;
    assert!(status.is_client_error(), "{status} {body}");

    let (status, body) =
        deploy(json!({ "image": "ghcr.io/acme/api:2", "targets": { "nodes": ["local"] } })).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["rollout"]["deployments"][0]["node"], "local");

    let rollback = |body: Value| h.api("POST", "/projects/shop/services/api/rollback", Some(body));
    let (status, body) = rollback(json!({ "targets": { "tags": ["Not A Tag"] } })).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = rollback(json!({ "targets": { "zones": ["eu"] } })).await;
    assert!(status.is_client_error(), "{status} {body}");
    h.app.shutdown().await;
}

#[tokio::test]
async fn webhook_targets_are_signed_and_only_narrow() {
    let h = harness().await;
    h.shop().await;
    let secret = h.webhook_secret().await;
    let hook = |body: &'static str| {
        let signature = sign(secret.as_bytes(), NOW, body.as_bytes());
        h.hook("shop/api", body, Some(NOW.to_string()), Some(signature))
    };

    // A node the service is not placed on selects nothing.
    let (status, body) =
        hook(r#"{"image":"ghcr.io/acme/api:2","targets":{"nodes":["edge-9"]}}"#).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    let (status, body) =
        hook(r#"{"image":"ghcr.io/acme/api:2","targets":{"tags":["Not A Tag"]}}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = hook(r#"{"image":"ghcr.io/acme/api:2","targets":{"zones":["eu"]}}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) =
        hook(r#"{"image":"ghcr.io/acme/api:2","targets":{"nodes":["local"]}}"#).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["rollout"]["deployments"][0]["node"], "local");

    // The targets are part of the signed body.
    let signature = sign(secret.as_bytes(), NOW + 1, PAYLOAD.as_bytes());
    let (status, _) = h
        .hook(
            "shop/api",
            r#"{"image":"ghcr.io/acme/api:sha-abc123","targets":{"nodes":["local"]}}"#,
            Some((NOW + 1).to_string()),
            Some(signature),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    h.app.shutdown().await;
}

// --- Registry credentials ------------------------------------------------------

const GHCR_TOKEN: &str = "ghp_api-registry-canary";

#[tokio::test]
async fn registry_credentials_are_write_only_and_audited() {
    let h = harness().await;
    let (status, body, text) = h
        .call(
            "PUT",
            "/api/v1/registries/GHCR.IO",
            Some(json!({ "username": "acme-bot", "password": GHCR_TOKEN })),
            Some(&h.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(body["host"], "ghcr.io");
    assert_eq!(body["username"], "acme-bot");
    assert!(body.get("password").is_none());
    assert!(!text.contains(GHCR_TOKEN));
    let created_at = body["created_at"].clone();

    // Replacing keeps one credential per host.
    h.clock.advance(Duration::from_secs(5));
    let (status, body) = h
        .api(
            "PUT",
            "/registries/ghcr.io",
            Some(json!({ "username": "other-bot", "password": "ghp_rotated" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["created_at"], created_at);
    assert_ne!(body["updated_at"], created_at);
    let (status, _) = h
        .api(
            "PUT",
            "/registries/index.docker.io",
            Some(json!({ "username": "hub", "password": "dckr_pat" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body, text) = h
        .call("GET", "/api/v1/registries", None, Some(&h.token))
        .await;
    assert_eq!(status, StatusCode::OK);
    let hosts: Vec<&str> = body
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["host"].as_str().unwrap())
        .collect();
    assert_eq!(hosts, ["docker.io", "ghcr.io"]);
    assert_eq!(body[1]["username"], "other-bot");
    for secret in [GHCR_TOKEN, "ghp_rotated", "dckr_pat", "password"] {
        assert!(!text.contains(secret), "{text}");
    }

    for (uri, payload) in [
        (
            "/registries/not%20a%20host",
            json!({ "username": "u", "password": "p" }),
        ),
        (
            "/registries/ghcr.io",
            json!({ "username": "", "password": "p" }),
        ),
        (
            "/registries/ghcr.io",
            json!({ "username": "a:b", "password": "p" }),
        ),
        (
            "/registries/ghcr.io",
            json!({ "username": "u", "password": "" }),
        ),
    ] {
        let (status, body) = h.api("PUT", uri, Some(payload)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
    }

    let (status, _) = h.api("DELETE", "/registries/ghcr.io", None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = h.api("DELETE", "/registries/ghcr.io", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, audit, text) = h.call("GET", "/api/v1/audit", None, Some(&h.token)).await;
    assert_eq!(status, StatusCode::OK);
    let actions: Vec<(&str, &str)> = audit
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["action"].as_str().unwrap(), e["target"].as_str().unwrap()))
        .collect();
    assert!(actions.contains(&("registry.set", "/api/v1/registries/GHCR.IO")));
    assert!(actions.contains(&("registry.delete", "/api/v1/registries/ghcr.io")));
    for secret in [GHCR_TOKEN, "ghp_rotated", "dckr_pat"] {
        assert!(!text.contains(secret), "{text}");
    }
}

#[tokio::test]
async fn registry_credentials_need_the_admin_scope() {
    let h = harness().await;
    for scope in [Scope::Read, Scope::Deploy] {
        let token = h.token_with(scope).await;
        let (status, _, _) = h
            .call("GET", "/api/v1/registries", None, Some(&token))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{scope}");
        let (status, _, _) = h
            .call(
                "PUT",
                "/api/v1/registries/ghcr.io",
                Some(json!({ "username": "u", "password": GHCR_TOKEN })),
                Some(&token),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{scope}");
        let (status, _, _) = h
            .call("DELETE", "/api/v1/registries/ghcr.io", None, Some(&token))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{scope}");
    }
    let (status, _, _) = h.call("GET", "/api/v1/registries", None, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(h.app.registry_credentials().await.unwrap().len(), 0);
}

#[tokio::test]
async fn deploys_hand_the_matching_registry_credential_to_the_agent() {
    let h = harness().await;
    h.shop().await;
    let (status, _) = h
        .api(
            "PUT",
            "/registries/ghcr.io",
            Some(json!({ "username": "acme-bot", "password": GHCR_TOKEN })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    for image in ["ghcr.io/acme/api:2", "nginx:1"] {
        h.clock.advance(Duration::from_secs(1));
        let (status, body) = h
            .api(
                "POST",
                "/projects/shop/services/api/deployments",
                Some(json!({ "image": image })),
            )
            .await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        h.app.shutdown().await;
    }
    // A rollback to the ghcr.io release gets the credential again.
    let (status, body) = h
        .api("POST", "/projects/shop/services/api/rollback", None)
        .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    h.app.shutdown().await;

    let requests = h.agent.requests.lock().unwrap().clone();
    let auths: Vec<Option<(String, String, Vec<u8>)>> = requests
        .iter()
        .map(|r| {
            r.registry_auth.as_ref().map(|a| {
                (
                    a.host.to_string(),
                    a.username.clone(),
                    a.password.expose().to_vec(),
                )
            })
        })
        .collect();
    let ghcr = Some((
        "ghcr.io".to_owned(),
        "acme-bot".to_owned(),
        GHCR_TOKEN.as_bytes().to_vec(),
    ));
    assert_eq!(auths, [ghcr.clone(), None, ghcr]);
    assert_eq!(requests[2].deployment.trigger.as_str(), "rollback");
    // Debug output (logs) never shows the token.
    assert!(!format!("{requests:?}").contains(GHCR_TOKEN));
}

#[tokio::test]
async fn a_credential_that_does_not_open_fails_the_deploy_before_anything_is_recorded() {
    let h = harness().await;
    h.shop().await;
    let (status, _) = h
        .api(
            "PUT",
            "/registries/ghcr.io",
            Some(json!({ "username": "acme-bot", "password": GHCR_TOKEN })),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    // Tamper with the row: the username no longer matches the sealed value.
    let host = zefir_domain::RegistryHost::new("ghcr.io").unwrap();
    let mut stored = h.repos.registries.get(&host).await.unwrap().unwrap();
    stored.username = "intruder".to_owned();
    h.repos.registries.upsert(&stored).await.unwrap();

    let (status, body) = h
        .api(
            "POST",
            "/projects/shop/services/api/deployments",
            Some(json!({ "image": "ghcr.io/acme/api:2" })),
        )
        .await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{body}");
    assert!(!body.to_string().contains(GHCR_TOKEN));
    h.app.shutdown().await;
    assert!(h.agent.requests.lock().unwrap().is_empty());
    let (_, deployments) = h
        .api("GET", "/projects/shop/services/api/deployments", None)
        .await;
    assert_eq!(deployments.as_array().unwrap().len(), 0);
    let (_, releases) = h
        .api("GET", "/projects/shop/services/api/releases", None)
        .await;
    assert_eq!(releases.as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn the_catalog_lists_and_shows_templates() {
    let h = harness().await;
    let (status, body) = h.api("GET", "/templates", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let templates = body.as_array().unwrap();
    assert!(templates.len() >= 40);
    let names: Vec<&str> = templates
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    let mut sorted = names.clone();
    sorted.sort_by_key(|n| n.to_ascii_lowercase());
    assert_eq!(names, sorted, "sorted by name");

    let (status, wp) = h.api("GET", "/templates/wordpress", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(wp["category"], "cms");
    assert_eq!(wp["needs_domain"], true);
    assert!(
        wp["description"]["es"]
            .as_str()
            .is_some_and(|d| !d.is_empty())
    );
    assert_eq!(wp["services"][0]["name"], "db");
    assert_eq!(wp["services"][0]["connection"], "mysql");
    assert_eq!(wp["services"][1]["depends_on"], json!(["db"]));
    assert!(
        wp["secrets"]
            .as_array()
            .unwrap()
            .contains(&json!("db_password"))
    );
    let text = wp.to_string();
    assert!(
        !text.contains("secret_env") && !text.contains("${secret."),
        "{text}"
    );

    let (_, pg) = h.api("GET", "/templates/postgresql", None).await;
    assert_eq!(pg["needs_domain"], false);
    let (_, pgadmin) = h.api("GET", "/templates/pgadmin", None).await;
    assert_eq!(
        pgadmin["inputs"],
        json!([{
            "key": "admin_email",
            "kind": "email",
            "label": { "en": "Admin email", "es": "Correo del administrador" },
            "required": true,
            "default": null,
        }])
    );
    let (status, _) = h.api("GET", "/templates/portainer", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Every template has a logo, served as an inert SVG.
    assert_eq!(wp["logo_url"], "/api/v1/templates/wordpress/logo");
    let (status, _, svg) = h
        .call(
            "GET",
            "/api/v1/templates/wordpress/logo",
            None,
            Some(&h.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        svg.starts_with("<svg") && svg.contains("WordPress"),
        "{svg}"
    );
    let (status, _, _) = h
        .call(
            "GET",
            "/api/v1/templates/portainer/logo",
            None,
            Some(&h.token),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _, _) = h
        .call("GET", "/api/v1/templates/wordpress/logo", None, None)
        .await;
    assert_eq!(
        status,
        StatusCode::UNAUTHORIZED,
        "admin scope, like the catalog"
    );
}

/// Polls `condition` until it holds (5 s at most).
async fn until(what: &str, mut condition: impl FnMut() -> bool) {
    for _ in 0..500 {
        if condition() {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!("timed out waiting for {what}");
}

impl Harness {
    /// The services the agent was asked to deploy, in order.
    fn deployed_services(&self) -> Vec<String> {
        self.agent
            .requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| r.definition.service.name.to_string())
            .collect()
    }
}

#[tokio::test]
async fn instantiating_a_database_creates_the_project_secrets_and_deploys_it() {
    let h = harness().await;
    let (status, body) = h
        .api(
            "POST",
            "/templates/postgresql/instantiate",
            Some(json!({ "project": "pg" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["project"]["name"], "pg");
    assert_eq!(body["project"]["display_name"], "PostgreSQL");
    assert_eq!(body["deploy_order"], json!([["db"]]));
    let db = &body["services"][0];
    assert_eq!(db["name"], "db");
    assert_eq!(db["port"], Value::Null, "databases stay internal");
    assert_eq!(db["deploy_strategy"], "stop-first");
    assert_eq!(db["probe"]["kind"], "tcp");
    assert_eq!(db["probe"]["port"], 5432);
    assert_eq!(
        db["volumes"],
        json!([{ "source": "pg-db-data", "target": "/var/lib/postgresql", "read_only": false }])
    );
    assert_eq!(
        db["connection"]["url"],
        "postgresql://app:<password>@db:5432/app"
    );
    assert_eq!(db["connection"]["password_secret"], "POSTGRES_PASSWORD");
    assert_eq!(db["connection"]["url_secret"], "DB_URL");

    // The generated password is returned once…
    let secrets = body["secrets"].as_array().unwrap();
    assert_eq!(secrets.len(), 1);
    assert_eq!(secrets[0]["name"], "db_password");
    assert_eq!(secrets[0]["used_by"], json!(["db/POSTGRES_PASSWORD"]));
    let password = secrets[0]["value"].as_str().unwrap().to_owned();
    assert_eq!(password.len(), 32);
    assert!(password.bytes().all(|b| b.is_ascii_alphanumeric()));

    // …and never again: it is sealed, as a service secret and inside the
    // project's connection URL.
    let (_, service_secrets) = h.api("GET", "/projects/pg/services/db/secrets", None).await;
    assert_eq!(service_secrets[0]["key"], "POSTGRES_PASSWORD");
    let (_, project_secrets) = h.api("GET", "/projects/pg/secrets", None).await;
    assert_eq!(project_secrets[0]["key"], "DB_URL");
    for uri in [
        "/projects/pg",
        "/projects/pg/services/db",
        "/projects/pg/secrets",
        "/projects/pg/services/db/secrets",
        "/templates/postgresql",
    ] {
        let (_, body) = h.api("GET", uri, None).await;
        assert!(!body.to_string().contains(&password), "{uri} leaks it");
    }

    until("the database deployment", || {
        h.deployed_services() == ["db"]
    })
    .await;
    let request = h.agent.requests.lock().unwrap()[0].clone();
    assert_eq!(request.release.image.as_str(), "postgres:18.7-trixie");
    assert!(
        request
            .definition
            .secrets
            .iter()
            .any(|(key, _)| key.as_str() == "POSTGRES_PASSWORD")
    );

    let (_, audit) = h.api("GET", "/audit", None).await;
    assert!(
        audit
            .as_array()
            .unwrap()
            .iter()
            .any(|e| e["action"] == "template.instantiate"),
        "{audit}"
    );
    assert!(!audit.to_string().contains(&password));
    h.app.shutdown().await;
}

#[tokio::test]
async fn templates_deploy_in_dependency_order() {
    let h = harness().await;
    h.agent.gate.forget_permits(1_000);
    let (status, body) = h
        .api(
            "POST",
            "/templates/wordpress/instantiate",
            Some(json!({ "project": "blog", "domain": "blog.example.com", "display_name": "My blog" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["project"]["display_name"], "My blog");
    assert_eq!(body["deploy_order"], json!([["db"], ["web"]]));
    assert_eq!(body["services"][1]["port"], 80);
    assert_eq!(body["services"][1]["domains"], json!(["blog.example.com"]));
    let used_by: Vec<&Value> = body["secrets"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|s| s["name"] == "db_password")
        .map(|s| &s["used_by"])
        .collect();
    assert_eq!(
        used_by,
        [&json!(["db/MYSQL_PASSWORD", "web/WORDPRESS_DB_PASSWORD"])]
    );

    // The web service waits until the database is deployed.
    until("the database deployment", || {
        h.deployed_services() == ["db"]
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert_eq!(h.deployed_services(), ["db"], "web waits for db");
    h.agent.gate.add_permits(1_000);
    until("the web deployment", || {
        h.deployed_services() == ["db", "web"]
    })
    .await;
    let (_, web) = h.api("GET", "/projects/blog/services/web", None).await;
    assert_eq!(web["connection"], Value::Null);
    let (_, db) = h.api("GET", "/projects/blog/services/db", None).await;
    assert_eq!(
        db["connection"]["url"],
        "mysql://wordpress:<password>@db:3306/wordpress"
    );
    h.app.shutdown().await;
}

#[tokio::test]
async fn a_failed_dependency_stops_the_chain() {
    let h = harness().await;
    h.agent
        .failing
        .lock()
        .unwrap()
        .insert("mysql:8.4.13".to_owned());
    let (status, _) = h
        .api(
            "POST",
            "/templates/wordpress/instantiate",
            Some(json!({ "project": "blog", "domain": "blog.example.com" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    until("the database deployment", || {
        h.deployed_services() == ["db"]
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(1_500)).await;
    assert_eq!(h.deployed_services(), ["db"], "web is never deployed");
    // The services exist: the operator deploys them after fixing the cause.
    let (status, _) = h.api("GET", "/projects/blog/services/web", None).await;
    assert_eq!(status, StatusCode::OK);
    h.app.shutdown().await;
}

#[tokio::test]
async fn instantiation_input_is_checked_before_anything_is_created() {
    let h = harness().await;
    h.shop().await;
    for (template, body, expected) in [
        ("nope", json!({ "project": "x" }), StatusCode::NOT_FOUND),
        (
            "wordpress",
            json!({ "project": "x" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "postgresql",
            json!({ "project": "x", "domain": "db.example.com" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "postgresql",
            json!({ "project": "Not A Slug" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "postgresql",
            json!({ "project": "x", "inputs": { "nope": "1" } }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "pgadmin",
            json!({ "project": "x", "domain": "pga.example.com" }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "pgadmin",
            json!({ "project": "x", "domain": "pga.example.com", "inputs": { "admin_email": "nope" } }),
            StatusCode::BAD_REQUEST,
        ),
        (
            "postgresql",
            json!({ "project": "x", "node": "elsewhere" }),
            StatusCode::NOT_FOUND,
        ),
        (
            "postgresql",
            json!({ "project": "shop" }),
            StatusCode::CONFLICT,
        ),
    ] {
        let (status, out) = h
            .api(
                "POST",
                &format!("/templates/{template}/instantiate"),
                Some(body.clone()),
            )
            .await;
        assert_eq!(status, expected, "{template} {body}: {out}");
    }
    let (_, projects) = h.api("GET", "/projects", None).await;
    assert_eq!(projects.as_array().unwrap().len(), 1, "only shop exists");
    let (_, services) = h.api("GET", "/projects/shop/services", None).await;
    assert_eq!(services.as_array().unwrap().len(), 1, "shop is untouched");

    // A domain already routed elsewhere: the half-created project is removed.
    let (_, api) = h.api("GET", "/projects/shop/services/api", None).await;
    let taken = api["domains"][0].as_str().unwrap().to_owned();
    let (status, _) = h
        .api(
            "POST",
            "/templates/uptime-kuma/instantiate",
            Some(json!({ "project": "status", "domain": taken })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = h.api("GET", "/projects/status", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "nothing is left behind");

    // With every input: created, the email reaches the plain environment.
    let (status, body) = h
        .api(
            "POST",
            "/templates/pgadmin/instantiate",
            Some(json!({ "project": "pga", "domain": "pga.example.com", "inputs": { "admin_email": "ops@example.com" } })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert!(
        body["services"][0]["env"]
            .as_array()
            .unwrap()
            .contains(&json!("PGADMIN_DEFAULT_EMAIL"))
    );
    h.app.shutdown().await;
}

// --- Docker Compose import ------------------------------------------------------

const COMPOSE: &str = "\
services:
  web:
    image: ghcr.io/acme/web:1
    restart: always
    ports: [\"8080:3000\"]
    environment:
      DATABASE_URL: postgres://app:${DB_PASS}@db/app
      GREETING: ${GREETING}
    volumes: [\"uploads:/uploads\"]
  db:
    image: postgres:18
    restart: always
    environment:
      POSTGRES_PASSWORD: ${DB_PASS}
    volumes: [\"data:/var/lib/postgresql\"]
volumes:
  uploads:
  data:
";

fn compose_body() -> Value {
    json!({
        "project": "blog",
        "display_name": "My blog",
        "file": COMPOSE,
        "env": "DB_PASS=hunter2\nGREETING=hello\n",
        "services": { "web": { "domains": ["blog.example.com/app"] } },
    })
}

/// `body` with the digest of its preview.
async fn previewed(h: &Harness, mut body: Value) -> Value {
    let (status, preview) = h.api("POST", "/compose/preview", Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert!(preview["digest"].is_string(), "{preview}");
    body["digest"] = preview["digest"].clone();
    body
}

/// Collects log lines.
#[derive(Clone, Default)]
struct LogBuffer(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for LogBuffer {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn a_compose_file_is_previewed_and_imported() {
    let logs = LogBuffer::default();
    let writer = logs.clone();
    let _guard = tracing::subscriber::set_default(
        tracing_subscriber::fmt()
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || writer.clone())
            .finish(),
    );
    let h = harness().await;
    let (status, preview, text) = h
        .call(
            "POST",
            "/api/v1/compose/preview",
            Some(compose_body()),
            Some(&h.token),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{text}");
    assert_eq!(preview["blocked"], false);
    assert_eq!(preview["conflicts"], json!([]));
    assert_eq!(preview["deploy_order"], json!([["db"], ["web"]]));
    let web = &preview["services"][0];
    assert_eq!(web["domains"], json!(["blog.example.com/app"]));
    assert_eq!(web["port"], 3000);
    assert_eq!(web["inferred"], json!(["db"]));
    assert_eq!(
        web["variables"],
        json!([
            { "name": "DATABASE_URL", "secret": true, "detected": "looks", "empty": false, "value": null },
            { "name": "GREETING", "secret": false, "detected": null, "empty": false, "value": "hello" },
        ])
    );
    assert!(!text.contains("hunter2"), "{text}");
    // Nothing was stored.
    let (status, _) = h.api("GET", "/projects/blog", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let mut body = compose_body();
    body["digest"] = preview["digest"].clone();
    let (status, created, text) = h
        .call("POST", "/api/v1/compose/import", Some(body), Some(&h.token))
        .await;
    assert_eq!(status, StatusCode::CREATED, "{text}");
    assert!(!text.contains("hunter2"), "{text}");
    assert_eq!(created["project"]["display_name"], "My blog");
    assert_eq!(created["deploy_order"], json!([["db"], ["web"]]));
    let (web, db) = (&created["services"][0], &created["services"][1]);
    assert_eq!(web["port"], 3000);
    assert_eq!(web["domains"], json!(["blog.example.com/app"]));
    assert_eq!(web["env"], json!(["GREETING"]));
    assert_eq!(web["deploy_strategy"], "stop-first");
    assert_eq!(db["port"], Value::Null);
    assert_eq!(db["probe"]["port"], 5432);
    assert_eq!(
        db["volumes"],
        json!([{ "source": "blog--data", "target": "/var/lib/postgresql", "read_only": false }])
    );
    until("both deployments", || {
        h.deployed_services() == ["db", "web"]
    })
    .await;
    let request = h.agent.requests.lock().unwrap()[1].clone();
    assert!(
        request
            .definition
            .secrets
            .iter()
            .any(|(key, _)| key.as_str() == "DATABASE_URL")
    );

    let (_, _, audit) = h.call("GET", "/api/v1/audit", None, Some(&h.token)).await;
    assert!(audit.contains("compose.preview") && audit.contains("compose.import"));
    assert!(!audit.contains("hunter2"));
    h.app.shutdown().await;
    let logs = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(logs.contains("compose file imported"), "{logs}");
    assert!(!logs.contains("hunter2"), "{logs}");
}

#[tokio::test]
async fn only_what_was_previewed_is_imported() {
    let h = harness().await;
    let body = previewed(&h, compose_body()).await;
    let change = |pointer: &str, value: Value| {
        let mut body = body.clone();
        *body.pointer_mut(pointer).unwrap() = value;
        body
    };
    for changed in [
        change("/file", json!(COMPOSE.replace("web:1", "web:2"))),
        change("/env", json!("DB_PASS=hunter3\nGREETING=hello\n")),
        change("/env", json!("DB_PASS=hunter2\nGREETING=bye\n")),
        change("/services/web/domains", json!(["blog.example.com"])),
        change(
            "/services/web",
            json!({ "domains": ["blog.example.com/app"],
                                        "secrets": { "GREETING": true } }),
        ),
        change("/project", json!("other")),
        change("/display_name", json!("Other")),
        change("/digest", json!("00")),
        change("/digest", Value::Null),
    ] {
        let (status, error) = h.api("POST", "/compose/import", Some(changed)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{error}");
        assert!(
            error["error"]
                .as_str()
                .unwrap()
                .contains("preview it again")
        );
    }
    let (_, projects) = h.api("GET", "/projects", None).await;
    assert_eq!(projects, json!([]));
    // A comment changes nothing.
    let same = change("/file", json!(format!("{COMPOSE}# bye\n")));
    let (status, created) = h.api("POST", "/compose/import", Some(same.clone())).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    // A repeated import finds the project, and leaves it alone.
    let (status, error) = h.api("POST", "/compose/import", Some(same)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    let (_, services) = h.api("GET", "/projects/blog/services", None).await;
    assert_eq!(services.as_array().unwrap().len(), 2);
    h.app.shutdown().await;
}

#[tokio::test]
async fn a_blocked_compose_file_creates_nothing() {
    let h = harness().await;
    let mut body = compose_body();
    body["env"] = json!("GREETING=hello");
    body["host_paths"] = json!(["/srv/other"]);
    let (status, preview) = h.api("POST", "/compose/preview", Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        (&preview["blocked"], &preview["digest"]),
        (&json!(true), &Value::Null)
    );
    body["digest"] = json!("00");
    let (status, error) = h.api("POST", "/compose/import", Some(body)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let codes: Vec<&str> = error["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|f| f["level"] == "blocker")
        .map(|f| f["code"].as_str().unwrap())
        .collect();
    assert_eq!(
        codes,
        ["variable-unset", "variable-unset", "choice-unknown"]
    );
    assert_eq!(error["findings"][0]["line"], 7);

    // The Docker socket has no confirmation, for an administrator either.
    let socket = COMPOSE.replace("uploads:/uploads", "/var/run/docker.sock:/x");
    let mut body = compose_body();
    body["file"] = json!(socket);
    body["host_paths"] = json!(["/var/run/docker.sock"]);
    let (_, preview) = h.api("POST", "/compose/preview", Some(body)).await;
    assert_eq!(preview["findings"][0]["code"], "host-path-refused");
    // Neither does invalid or hostile YAML reach the planner.
    for (file, code) in [
        ("services: [", "yaml-syntax"),
        ("a: &a [x,x,x]\nb: !reset 1\n", "yaml-unsupported"),
        (
            &format!("{}{}", "[".repeat(50), "]".repeat(50)),
            "yaml-too-complex",
        ),
    ] {
        let mut body = compose_body();
        body["file"] = json!(file);
        let (status, preview) = h.api("POST", "/compose/preview", Some(body)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(preview["findings"][0]["code"], code);
        assert_eq!(preview["digest"], Value::Null);
    }
    let (_, projects) = h.api("GET", "/projects", None).await;
    assert_eq!(projects, json!([]));
}

#[tokio::test]
async fn an_import_never_touches_what_exists() {
    let h = harness().await;
    h.shop().await;
    let mut body = compose_body();
    body["project"] = json!("shop");
    body["services"]["web"]["domains"] = json!(["api.shop.test"]);
    let (status, preview) = h.api("POST", "/compose/preview", Some(body.clone())).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(preview["digest"], Value::Null);
    let conflicts = preview["conflicts"].to_string();
    assert!(
        conflicts.contains("project `shop` already exists"),
        "{conflicts}"
    );
    assert!(conflicts.contains("api.shop.test"), "{conflicts}");

    // The project appears between the preview and the import.
    let body = previewed(&h, compose_body()).await;
    let (status, _) = h
        .api("POST", "/projects", Some(json!({ "name": "blog" })))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, error) = h.api("POST", "/compose/import", Some(body)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    let (_, services) = h.api("GET", "/projects/blog/services", None).await;
    assert_eq!(services, json!([]), "the other project is as it was");

    let mut body = compose_body();
    body["project"] = json!("new");
    body["node"] = json!("gone");
    let (_, preview) = h.api("POST", "/compose/preview", Some(body)).await;
    assert_eq!(preview["conflicts"], json!(["node `gone` does not exist"]));
}

#[tokio::test]
async fn a_failed_import_leaves_nothing_or_says_what_it_left() {
    let h = harness().await;
    sqlx::raw_sql(
        "CREATE TRIGGER no_db BEFORE INSERT ON services WHEN NEW.name = 'db' \
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&h.pool)
    .await
    .unwrap();
    let body = previewed(&h, compose_body()).await;
    let (status, error) = h.api("POST", "/compose/import", Some(body.clone())).await;
    assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{error}");
    let (_, projects) = h.api("GET", "/projects", None).await;
    assert_eq!(projects, json!([]), "web was created and removed again");
    assert_eq!(h.deployed_services(), [] as [&str; 0]);

    sqlx::raw_sql(
        "CREATE TRIGGER no_delete BEFORE DELETE ON projects \
         BEGIN SELECT RAISE(ABORT, 'refused'); END",
    )
    .execute(&h.pool)
    .await
    .unwrap();
    let (status, error) = h.api("POST", "/compose/import", Some(body)).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let message = error["error"].as_str().unwrap();
    assert!(
        message.contains("project `blog` was left behind"),
        "{message}"
    );
}

#[tokio::test]
async fn compose_requests_are_bounded_and_never_repeated() {
    let h = harness().await;
    for uri in ["/api/v1/compose/preview", "/api/v1/compose/import"] {
        let (status, _, _) = h.call("POST", uri, Some(compose_body()), None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        // Serde would quote the value it did not expect.
        for wrong in [
            json!({ "project": "blog", "file": COMPOSE, "services": "hunter2" }),
            json!({ "project": "blog", "file": COMPOSE, "hunter2": 1 }),
            json!({ "project": "blog" }),
        ] {
            let (status, error, text) = h.call("POST", uri, Some(wrong), Some(&h.token)).await;
            assert!(status.is_client_error(), "{error}");
            assert!(text.contains("docs/compose.md"), "{text}");
            assert!(!text.contains("hunter2"), "{text}");
        }
    }
    let env_files: std::collections::BTreeMap<String, &str> =
        (0..21).map(|i| (format!("{i}.env"), "")).collect();
    for (field, value, expected) in [
        (
            "file",
            json!("#".repeat(256 * 1024 + 1)),
            StatusCode::BAD_REQUEST,
        ),
        (
            "env",
            json!("#".repeat(64 * 1024 + 1)),
            StatusCode::BAD_REQUEST,
        ),
        ("env_files", json!(env_files), StatusCode::BAD_REQUEST),
        ("project", json!("Not A Slug"), StatusCode::BAD_REQUEST),
        (
            "file",
            json!("#".repeat(1024 * 1024)),
            StatusCode::PAYLOAD_TOO_LARGE,
        ),
    ] {
        let mut body = compose_body();
        body[field] = value;
        let (status, error) = h.api("POST", "/compose/preview", Some(body)).await;
        assert_eq!(status, expected, "{field}: {error}");
    }
}
