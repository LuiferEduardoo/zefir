//! HTTP API tests through `tower::ServiceExt::oneshot`, with in-memory SQLite, the
//! real cipher and a fake agent.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio::sync::Semaphore;
use tower::ServiceExt as _;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository, SqliteDeploymentRepository,
    SqliteDomainRepository, SqliteProjectRepository, SqliteReleaseRepository,
    SqliteSecretRepository, SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_agent::{AgentError, DeployRequest, ServiceDefinition};
use zefir_control::agent::NodeAgent;
use zefir_control::app::{ControlOptions, ControlPlane, NewToken, Repositories};
use zefir_control::http::router;
use zefir_control::webhook::sign;
use zefir_domain::ports::{DeploymentRepository, ManualClock, ReleaseRepository};
use zefir_domain::{Deployment, DeploymentStatus, Scope, Timestamp};

const NOW: i64 = 1_800_000_000;

/// Completes deployments instantly (once allowed by `gate`), like a deployer whose
/// every step succeeds, and records what it was asked to do.
struct FakeAgent {
    deployments: Arc<SqliteDeploymentRepository>,
    releases: Arc<SqliteReleaseRepository>,
    requests: Mutex<Vec<DeployRequest>>,
    calls: Mutex<Vec<String>>,
    gate: Semaphore,
}

#[async_trait]
impl NodeAgent for FakeAgent {
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        self.requests.lock().unwrap().push(request.clone());
        self.gate.acquire().await.unwrap().forget();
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
    router: Router,
    clock: Arc<ManualClock>,
    agent: Arc<FakeAgent>,
    token: String,
}

async fn harness_with(with_agent: bool) -> Harness {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let deployments = Arc::new(SqliteDeploymentRepository::new(pool.clone()));
    let releases = Arc::new(SqliteReleaseRepository::new(pool.clone()));
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        releases: releases.clone(),
        deployments: deployments.clone(),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool)),
    };
    let agent = Arc::new(FakeAgent {
        deployments,
        releases,
        requests: Mutex::default(),
        calls: Mutex::default(),
        gate: Semaphore::new(1_000),
    });
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW * 1_000)));
    let app = Arc::new(ControlPlane::new(
        repos,
        Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
        Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
        clock.clone(),
        with_agent.then(|| agent.clone() as Arc<dyn NodeAgent>),
        ControlOptions::default(),
    ));
    let (_, token) = app.create_token(NewToken::admin("tests")).await.unwrap();
    Harness {
        router: router(app.clone()),
        app,
        clock,
        agent,
        token: token.to_string(),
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
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["domains"], json!(["api.shop.test", "www.shop.test"]));
    assert_eq!(body["migrate_cmd"], json!(["./migrate", "up"]));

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

    let (_, list) = h
        .api(
            "GET",
            "/projects/shop/services/api/deployments?limit=5",
            None,
        )
        .await;
    assert_eq!(list.as_array().unwrap().len(), 1);
    let (_, service) = h.api("GET", "/projects/shop/services/api", None).await;
    assert_eq!(
        service["image"], "ghcr.io/acme/api:2",
        "the image is recorded"
    );

    let (status, _) = h.api("GET", "/deployments/not-an-id", None).await;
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
