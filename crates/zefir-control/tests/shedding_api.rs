//! Priority Shedding through the HTTP API (`tower::ServiceExt::oneshot`), with an
//! in-memory Control Plane and a fake agent holding the shedding state.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository, SqliteDeploymentRepository,
    SqliteDomainRepository, SqliteNodeRepository, SqliteProjectRepository, SqliteReleaseRepository,
    SqliteSecretRepository, SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_agent::shedding::{PolicySource, ShedStatus};
use zefir_agent::{AgentError, DeployRequest, ServiceDefinition};
use zefir_control::agent::NodeAgent;
use zefir_control::app::{ControlOptions, ControlPlane, LocalAgent, NewToken, Repositories};
use zefir_control::http::router;
use zefir_domain::monitor::ServiceRef;
use zefir_domain::ports::ManualClock;
use zefir_domain::shedding::{
    ShedAction, ShedActionKind, ShedEntry, ShedPhase, ShedPolicy, ShedSnapshot,
};
use zefir_domain::{Deployment, NodeName, ProjectName, ServiceId, ServiceName, Tier, Timestamp};

const NOW: i64 = 1_800_000_000_000;

/// Keeps a shedding status and records what the Control Plane asked.
struct FakeAgent {
    status: Mutex<ShedStatus>,
    calls: Mutex<Vec<String>>,
}

impl FakeAgent {
    fn new() -> Self {
        Self {
            status: Mutex::new(ShedStatus {
                policy: ShedPolicy::default(),
                source: PolicySource::Config,
                state: ShedSnapshot::initial(Timestamp::from_millis(NOW)),
            }),
            calls: Mutex::default(),
        }
    }

    fn call(&self, what: impl Into<String>) {
        self.calls.lock().unwrap().push(what.into());
    }

    fn shed(&self, id: ServiceId, name: &str) {
        let service = ServiceRef {
            id,
            project: ProjectName::new("shop").unwrap(),
            name: ServiceName::new(name).unwrap(),
        };
        let mut status = self.status.lock().unwrap();
        status.state.phase = ShedPhase::SheddingT3;
        status.state.last_action = Some(ShedAction {
            kind: ShedActionKind::Stop,
            services: vec![service.clone()],
            at: Timestamp::from_millis(NOW),
        });
        status.state.shed.push(ShedEntry {
            service,
            tier: Tier::Expendable,
            since: Timestamp::from_millis(NOW),
        });
    }
}

#[async_trait]
impl NodeAgent for FakeAgent {
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        self.call("deploy");
        Ok(request.deployment)
    }
    async fn recover(
        &self,
        deployment: Deployment,
        _definition: ServiceDefinition,
    ) -> Result<Deployment, AgentError> {
        Ok(deployment)
    }
    async fn start(&self, d: ServiceDefinition) -> Result<(), AgentError> {
        self.call(format!("start {}", d.service.name));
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
    async fn shedding(&self) -> Result<ShedStatus, AgentError> {
        Ok(self.status.lock().unwrap().clone())
    }
    async fn set_shed_policy(&self, policy: ShedPolicy) -> Result<ShedStatus, AgentError> {
        policy.validate()?;
        let mut status = self.status.lock().unwrap();
        status.policy = policy;
        status.source = PolicySource::Api;
        Ok(status.clone())
    }
    async fn reset_shed_policy(&self) -> Result<ShedStatus, AgentError> {
        let mut status = self.status.lock().unwrap();
        status.policy = ShedPolicy::default();
        status.source = PolicySource::Config;
        Ok(status.clone())
    }
    async fn release_all_shed(&self) -> Result<ShedStatus, AgentError> {
        self.call("release-all");
        let mut status = self.status.lock().unwrap();
        status.state.shed.clear();
        status.state.phase = ShedPhase::Normal;
        Ok(status.clone())
    }
    async fn pause_shedding(&self, paused: bool) -> Result<ShedStatus, AgentError> {
        let mut status = self.status.lock().unwrap();
        status.state.paused = paused;
        Ok(status.clone())
    }
}

/// An agent without shedding (the trait's defaults).
struct NoShedding;

#[async_trait]
impl NodeAgent for NoShedding {
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        Ok(request.deployment)
    }
    async fn recover(&self, d: Deployment, _: ServiceDefinition) -> Result<Deployment, AgentError> {
        Ok(d)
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
}

struct Harness {
    router: Router,
    token: String,
}

async fn harness(agent: Arc<dyn NodeAgent>) -> Harness {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        registries: Arc::new(
            zefir_adapters::sqlite::SqliteRegistryCredentialRepository::new(pool.clone()),
        ),
        releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
        deployments: Arc::new(SqliteDeploymentRepository::new(pool.clone())),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
        nodes: Arc::new(SqliteNodeRepository::new(pool.clone())),
    };
    let app = Arc::new(ControlPlane::new(
        repos,
        Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
        Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
        Arc::new(ManualClock::new(Timestamp::from_millis(NOW))),
        ControlOptions::default(),
    ));
    app.start_fleet(Some(LocalAgent {
        name: NodeName::new("local").unwrap(),
        agent,
    }))
    .await
    .unwrap();
    let (_, token) = app.create_token(NewToken::admin("tests")).await.unwrap();
    Harness {
        router: router(app),
        token: token.to_string(),
    }
}

impl Harness {
    async fn api(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{uri}"))
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token));
        let request = match body {
            Some(body) => {
                request = request.header(header::CONTENT_TYPE, "application/json");
                request.body(Body::from(body.to_string()))
            }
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
}

#[tokio::test]
async fn status_and_operator_actions() {
    let agent = Arc::new(FakeAgent::new());
    let h = harness(agent.clone()).await;
    let (status, body) = h.api("GET", "/shedding/status", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["phase"], "normal");
    assert_eq!(body["enabled"], true);
    assert_eq!(body["paused"], false);
    assert_eq!(body["policy_source"], "config");
    assert_eq!(body["shed"], json!([]));
    assert_eq!(body["last_action"], Value::Null);

    let id = ServiceId::generate();
    agent.shed(id, "batch");
    let (_, body) = h.api("GET", "/shedding/status", None).await;
    assert_eq!(body["phase"], "shedding_t3");
    assert_eq!(body["shed"][0]["id"], id.to_string());
    assert_eq!(body["shed"][0]["name"], "batch");
    assert_eq!(body["shed"][0]["tier"], "expendable");
    assert_eq!(body["shed"][0]["since"], NOW);
    assert_eq!(body["last_action"]["kind"], "stop");
    assert_eq!(body["last_action"]["services"][0]["project"], "shop");

    let (status, body) = h.api("POST", "/shedding/pause", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["paused"], true);
    let (_, body) = h.api("POST", "/shedding/resume", None).await;
    assert_eq!(body["paused"], false);

    let (status, body) = h.api("POST", "/shedding/release-all", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["phase"], "normal");
    assert_eq!(body["shed"], json!([]));
    assert_eq!(*agent.calls.lock().unwrap(), ["release-all"]);
}

#[tokio::test]
async fn policy_can_be_read_overridden_and_reset() {
    let h = harness(Arc::new(FakeAgent::new())).await;
    let (status, body) = h.api("GET", "/shedding/policy", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["source"], "config");
    assert_eq!(body["policy"]["enabled"], true);
    assert_eq!(body["policy"]["expendable"]["memory_percent"], 85.0);
    assert_eq!(body["policy"]["expendable"]["sustain_secs"], 60);
    assert_eq!(body["policy"]["normal"]["memory_percent"], 95.0);
    assert_eq!(body["policy"]["recovery"]["sustain_secs"], 300);
    assert_eq!(body["policy"]["cooldown_secs"], 120);
    assert_eq!(body["policy"]["stagger_secs"], 30);

    // Recovery above the trigger, unknown fields and zero durations are refused.
    for bad in [
        json!({ "recovery": { "memory_percent": 90, "cpu_percent": 50, "sustain_secs": 60 } }),
        json!({ "cooldown_secs": 0 }),
        json!({ "threshold": 3 }),
    ] {
        let (status, body) = h.api("PUT", "/shedding/policy", Some(bad.clone())).await;
        assert!(status.is_client_error(), "{bad} -> {status} {body}");
    }

    let (status, body) = h
        .api(
            "PUT",
            "/shedding/policy",
            Some(json!({
                "enabled": false,
                "expendable": { "memory_percent": 80, "cpu_percent": 100, "sustain_secs": 30 },
                "cooldown_secs": 600
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["source"], "api");
    assert_eq!(body["policy"]["enabled"], false);
    assert_eq!(body["policy"]["expendable"]["memory_percent"], 80.0);
    // Absent fields take their defaults.
    assert_eq!(body["policy"]["stagger_secs"], 30);
    let (_, body) = h.api("GET", "/shedding/status", None).await;
    assert_eq!(body["enabled"], false);
    assert_eq!(body["policy_source"], "api");

    let (status, body) = h.api("DELETE", "/shedding/policy", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["source"], "config");
    assert_eq!(body["policy"]["enabled"], true);
}

#[tokio::test]
async fn shed_services_are_reported_refuse_deploys_and_can_be_started() {
    let agent = Arc::new(FakeAgent::new());
    let h = harness(agent.clone()).await;
    let (status, _) = h
        .api("POST", "/projects", Some(json!({ "name": "shop" })))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, svc) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({ "name": "batch", "image": "busybox:1", "tier": "normal" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{svc}");
    assert_eq!(svc["shed"], false);

    // The tier is editable through the service update.
    let (status, svc) = h
        .api(
            "PUT",
            "/projects/shop/services/batch",
            Some(json!({ "image": "busybox:1", "tier": "expendable" })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{svc}");
    assert_eq!(svc["tier"], "expendable");

    let id: ServiceId = svc["id"].as_str().unwrap().parse().unwrap();
    agent.shed(id, "batch");
    let (_, svc) = h.api("GET", "/projects/shop/services/batch", None).await;
    assert_eq!(svc["shed"], true);
    let (_, list) = h.api("GET", "/projects/shop/services", None).await;
    assert_eq!(list[0]["shed"], true);

    // Deploying a shed service is refused: it would resurrect it behind
    // shedding's back.
    let (status, body) = h
        .api(
            "POST",
            "/projects/shop/services/batch/deployments",
            Some(json!({ "image": "busybox:2" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body.to_string().contains("shed"), "{body}");
    assert!(agent.calls.lock().unwrap().is_empty());

    // A manual start goes to the agent (which releases and pins it).
    let (status, _) = h
        .api("POST", "/projects/shop/services/batch/start", None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(*agent.calls.lock().unwrap(), ["start batch"]);
}

#[tokio::test]
async fn without_shedding_the_endpoints_answer_503_and_services_are_not_shed() {
    let h = harness(Arc::new(NoShedding)).await;
    for (method, uri) in [
        ("GET", "/shedding/status"),
        ("GET", "/shedding/policy"),
        ("DELETE", "/shedding/policy"),
        ("POST", "/shedding/release-all"),
        ("POST", "/shedding/pause"),
    ] {
        let (status, _) = h.api(method, uri, None).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{method} {uri}");
    }
    h.api("POST", "/projects", Some(json!({ "name": "shop" })))
        .await;
    let (status, svc) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({ "name": "batch", "image": "busybox:1" })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(svc["shed"], false);
}

#[tokio::test]
async fn shedding_endpoints_require_a_token() {
    let h = harness(Arc::new(FakeAgent::new())).await;
    let request = Request::builder()
        .uri("/api/v1/shedding/status")
        .body(Body::empty())
        .unwrap();
    let response = h.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
