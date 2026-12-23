//! Per-node routes through the HTTP API (`tower::ServiceExt::oneshot`): a
//! Control Plane with two remote nodes, `edge-1` and `edge-2` (both tagged
//! `prod`), reached through fake agents that record what they are asked.
//! Covers `/nodes`, `/nodes/{node}/…`, the default node of node-less routes,
//! `?node=` on service routes, merged logs and service instances.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use futures_util::StreamExt as _;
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
use zefir_agent::monitor::ServiceHealth;
use zefir_agent::shedding::{PolicySource, ShedStatus};
use zefir_agent::{AgentError, DeployRequest, ServiceDefinition};
use zefir_control::agent::{LogLines, NodeAgent};
use zefir_control::app::{
    ControlOptions, ControlPlane, LocalAgent, NewToken, ProjectInput, Repositories,
};
use zefir_control::fleet::DirectoryEntry;
use zefir_control::http::router;
use zefir_domain::monitor::{HealthState, MetricSeries, MetricsQuery, Resolution, ServiceRef};
use zefir_domain::ports::{LogLine, LogOptions, LogStream, ManualClock, NodeRepository as _};
use zefir_domain::shedding::{ShedEntry, ShedPolicy, ShedSnapshot};
use zefir_domain::{Deployment, Node, NodeId, NodeName, NodeTag, Tier, Timestamp};

const NOW: i64 = 1_800_000_000_000;

/// The agent of one node: answers from its own state and records every call
/// as `<what> <service>`.
struct FakeAgent {
    name: &'static str,
    connected: AtomicBool,
    calls: Mutex<Vec<String>>,
    /// Services its monitor watches, with their health.
    health: Mutex<Vec<ServiceHealth>>,
    /// Services its shedder stopped.
    shed: Mutex<Vec<ServiceRef>>,
    paused: AtomicBool,
}

impl FakeAgent {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            connected: AtomicBool::new(true),
            calls: Mutex::default(),
            health: Mutex::default(),
            shed: Mutex::default(),
            paused: AtomicBool::new(false),
        }
    }

    fn call(&self, what: impl Into<String>) {
        self.calls.lock().unwrap().push(what.into());
    }

    fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }

    fn offline(&self) -> Result<(), AgentError> {
        if self.connected.load(Ordering::SeqCst) {
            Ok(())
        } else {
            Err(AgentError::Offline(format!(
                "node `{}` is offline",
                self.name
            )))
        }
    }

    fn status(&self) -> ShedStatus {
        let mut state = ShedSnapshot::initial(Timestamp::from_millis(NOW));
        state.paused = self.paused.load(Ordering::SeqCst);
        state.shed = self
            .shed
            .lock()
            .unwrap()
            .iter()
            .map(|service| ShedEntry {
                service: service.clone(),
                tier: Tier::Expendable,
                since: Timestamp::from_millis(NOW),
            })
            .collect();
        ShedStatus {
            policy: ShedPolicy::default(),
            source: PolicySource::Config,
            state,
        }
    }
}

fn line(message: &str, at: i64) -> LogLine {
    LogLine {
        stream: LogStream::Stdout,
        message: message.to_owned(),
        at: Some(Timestamp::from_millis(at)),
    }
}

#[async_trait]
impl NodeAgent for FakeAgent {
    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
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
        self.offline()?;
        self.call(format!("start {}", d.service.name));
        Ok(())
    }
    async fn stop(&self, d: ServiceDefinition) -> Result<(), AgentError> {
        self.offline()?;
        self.call(format!("stop {}", d.service.name));
        Ok(())
    }
    async fn restart(&self, d: ServiceDefinition) -> Result<(), AgentError> {
        self.offline()?;
        self.call(format!("restart {}", d.service.name));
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
        d: ServiceDefinition,
        _options: LogOptions,
    ) -> Result<LogLines, AgentError> {
        self.offline()?;
        self.call(format!("logs {}", d.service.name));
        let lines = vec![
            Ok(line(&format!("{} says hi", self.name), 1)),
            Ok(line(&format!("{} says bye", self.name), 2)),
        ];
        Ok(futures_util::stream::iter(lines).boxed())
    }
    async fn metrics(&self, query: MetricsQuery) -> Result<MetricSeries, AgentError> {
        self.offline()?;
        self.call(format!("metrics {}", query.subject));
        Ok(MetricSeries {
            subject: query.subject,
            resolution: Resolution::Raw,
            points: Vec::new(),
        })
    }
    async fn health(&self) -> Result<Vec<ServiceHealth>, AgentError> {
        self.offline()?;
        self.call("health");
        Ok(self.health.lock().unwrap().clone())
    }
    async fn shedding(&self) -> Result<ShedStatus, AgentError> {
        self.offline()?;
        Ok(self.status())
    }
    async fn pause_shedding(&self, paused: bool) -> Result<ShedStatus, AgentError> {
        self.offline()?;
        self.call(format!("pause {paused}"));
        self.paused.store(paused, Ordering::SeqCst);
        Ok(self.status())
    }
    async fn release_all_shed(&self) -> Result<ShedStatus, AgentError> {
        self.offline()?;
        self.call("release-all");
        self.shed.lock().unwrap().clear();
        Ok(self.status())
    }
}

struct Harness {
    app: Arc<ControlPlane>,
    router: Router,
    token: String,
    edge1: Arc<FakeAgent>,
    edge2: Arc<FakeAgent>,
}

/// A Control Plane with `edge-1` and `edge-2` attached (and, with `local`,
/// the local node `main`), project `shop` and service `shop/api` placed on
/// `tags:prod`.
async fn harness(local: bool) -> Harness {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let nodes = Arc::new(SqliteNodeRepository::new(pool.clone()));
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
        nodes: nodes.clone(),
    };
    let app = Arc::new(ControlPlane::new(
        repos,
        Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
        Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
        Arc::new(ManualClock::new(Timestamp::from_millis(NOW))),
        ControlOptions::default(),
    ));
    let local = local.then(|| LocalAgent {
        name: NodeName::new("main").unwrap(),
        agent: Arc::new(FakeAgent::new("main")),
    });
    app.start_fleet(local).await.unwrap();
    let mut agents = Vec::new();
    for name in ["edge-1", "edge-2"] {
        let node = Node {
            id: NodeId::generate(),
            name: NodeName::new(name).unwrap(),
            tags: BTreeSet::from([NodeTag::new("prod").unwrap()]),
            created_at: Timestamp::from_millis(NOW),
        };
        nodes.insert(&node).await.unwrap();
        let agent = Arc::new(FakeAgent::new(name));
        app.fleet().insert(DirectoryEntry {
            id: node.id,
            name: node.name,
            local: false,
            agent: agent.clone(),
        });
        agents.push(agent);
    }
    app.create_project(ProjectInput {
        name: "shop".to_owned(),
        display_name: None,
        internal_network: false,
    })
    .await
    .unwrap();
    app.create_service(
        "shop",
        serde_json::from_value(json!({
            "name": "api",
            "image": "acme/api:1",
            "port": 8080,
            "placement": "tags:prod",
        }))
        .unwrap(),
    )
    .await
    .unwrap();
    let (_, token) = app.create_token(NewToken::admin("t")).await.unwrap();
    let edge2 = agents.pop().unwrap();
    let edge1 = agents.pop().unwrap();
    Harness {
        router: router(app.clone()),
        app,
        token: token.as_str().to_owned(),
        edge1,
        edge2,
    }
}

impl Harness {
    async fn raw(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, String) {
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
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn api(&self, method: &str, uri: &str) -> (StatusCode, Value) {
        let (status, text) = self.raw(method, uri, None).await;
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    async fn api_ref(&self) -> ServiceRef {
        let (service, _) = self.app.service("shop", "api").await.unwrap();
        ServiceRef {
            id: service.id,
            project: zefir_domain::ProjectName::new("shop").unwrap(),
            name: service.name,
        }
    }
}

fn health_of(service: ServiceRef, state: HealthState) -> ServiceHealth {
    ServiceHealth {
        service,
        state,
        since: Timestamp::from_millis(NOW),
        last_checked: None,
        last_error: None,
        consecutive_failures: 0,
        restarts: 0,
        crash_looping: false,
    }
}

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
async fn nodes_are_listed_and_shown_with_their_services() {
    let h = harness(false).await;
    h.edge2.connected.store(false, Ordering::SeqCst);

    let (status, nodes) = h.api("GET", "/nodes").await;
    assert_eq!(status, StatusCode::OK);
    let nodes = nodes.as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    let edge1 = &nodes[0];
    assert_eq!(edge1["name"], "edge-1");
    assert_eq!(edge1["tags"], json!(["prod"]));
    assert_eq!(edge1["status"], "pending");
    assert_eq!(edge1["local"], false);
    assert_eq!(edge1["connected"], true);
    assert_eq!(edge1["heartbeat"], Value::Null);
    for field in [
        "id",
        "agent_version",
        "last_seen_at",
        "cert_fingerprint",
        "cert_not_after",
        "created_at",
    ] {
        assert!(edge1.get(field).is_some(), "{field}");
    }
    assert_eq!(nodes[1]["name"], "edge-2");
    assert_eq!(nodes[1]["connected"], false);

    let (status, node) = h.api("GET", "/nodes/edge-2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(node["name"], "edge-2");
    assert_eq!(node["services"][0]["project"], "shop");
    assert_eq!(node["services"][0]["name"], "api");
    assert_eq!(h.api("GET", "/nodes/edge-9").await.0, StatusCode::NOT_FOUND);
    assert_eq!(h.api("GET", "/nodes/Bad!").await.0, StatusCode::BAD_REQUEST);
    // The enrollment tokens' route is not a node.
    let (status, _) = h.api("GET", "/nodes/enroll-tokens").await;
    assert_ne!(status, StatusCode::OK, "no enrollment configured: 503");

    // A revoked node is still shown; its routes answer 409.
    h.app.revoke_node("edge-2").await.unwrap();
    let (_, node) = h.api("GET", "/nodes/edge-2").await;
    assert_eq!(node["status"], "revoked");
    assert_eq!(node["services"], json!([]));
    let (status, body) = h.api("GET", "/nodes/edge-2/health").await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn node_routes_reach_their_node() {
    let h = harness(false).await;
    let (status, series) = h.api("GET", "/nodes/edge-2/metrics").await;
    assert_eq!(status, StatusCode::OK, "{series}");
    assert_eq!(series["subject"], "host");
    assert_eq!(h.edge2.take_calls(), ["metrics host"]);
    assert_eq!(h.edge1.take_calls(), Vec::<String>::new());

    let api = h.api_ref().await;
    h.edge1
        .health
        .lock()
        .unwrap()
        .push(health_of(api, HealthState::Healthy));
    let (status, health) = h.api("GET", "/nodes/edge-1/health").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(health[0]["service"]["name"], "api");
    assert_eq!(health[0]["state"], "healthy");
    let (_, health) = h.api("GET", "/nodes/edge-2/health").await;
    assert_eq!(health, json!([]));

    // Shedding, read and acted upon per node.
    let (status, body) = h.api("POST", "/nodes/edge-1/shedding/pause").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["paused"], true);
    let (_, body) = h.api("GET", "/nodes/edge-1/shedding/status").await;
    assert_eq!(body["paused"], true);
    let (_, body) = h.api("GET", "/nodes/edge-2/shedding/status").await;
    assert_eq!(body["paused"], false);
    let (status, body) = h.api("GET", "/nodes/edge-2/shedding/policy").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["source"], "config");
    let (status, _) = h.api("POST", "/nodes/edge-2/shedding/release-all").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h.edge2.take_calls().last().unwrap(), "release-all");
    let (status, body) = h.api("POST", "/nodes/edge-1/shedding/resume").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["paused"], false);

    // An offline node answers 503; an unknown one 404.
    h.edge2.connected.store(false, Ordering::SeqCst);
    let (status, body) = h.api("GET", "/nodes/edge-2/metrics").await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"], "node `edge-2` is offline");
    assert_eq!(
        h.api("GET", "/nodes/edge-9/metrics").await.0,
        StatusCode::NOT_FOUND
    );
    // The path names the node; the query must not.
    let (status, _) = h.api("GET", "/nodes/edge-1/metrics?node=edge-2").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn node_less_routes_need_a_node_when_none_is_the_default() {
    let h = harness(false).await;
    for uri in [
        "/metrics/host",
        "/health",
        "/shedding/status",
        "/shedding/policy",
    ] {
        let (status, body) = h.api("GET", uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
        assert!(
            body["error"].as_str().unwrap().contains("specify a node"),
            "{uri}: {body}"
        );
    }
    let (status, _) = h.api("POST", "/shedding/pause").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // `?node=` names one.
    let (status, _) = h.api("GET", "/metrics/host?node=edge-1").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h.edge1.take_calls(), ["metrics host"]);
    let (status, _) = h.api("GET", "/health?node=edge-2").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h.edge2.take_calls(), ["health"]);
}

#[tokio::test]
async fn node_less_routes_target_the_local_node_when_there_is_one() {
    let h = harness(true).await;
    let (status, _) = h.api("GET", "/metrics/host").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(h.edge1.take_calls(), Vec::<String>::new());
    assert_eq!(h.edge2.take_calls(), Vec::<String>::new());
    let (status, nodes) = h.api("GET", "/nodes").await;
    assert_eq!(status, StatusCode::OK);
    let main = &nodes.as_array().unwrap()[2];
    assert_eq!(main["name"], "main");
    assert_eq!(main["local"], true);
    assert_eq!(main["status"], "online");
}

#[tokio::test]
async fn service_commands_take_a_node() {
    let h = harness(false).await;
    // Without a node: every placed node.
    let (status, _) = h.api("POST", "/projects/shop/services/api/restart").await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(h.edge1.take_calls(), ["restart api"]);
    assert_eq!(h.edge2.take_calls(), ["restart api"]);

    // With one: that node only.
    let (status, _) = h
        .api("POST", "/projects/shop/services/api/restart?node=edge-2")
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(h.edge1.take_calls(), Vec::<String>::new());
    assert_eq!(h.edge2.take_calls(), ["restart api"]);
    let (status, _) = h
        .api("POST", "/projects/shop/services/api/start?node=edge-1")
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(h.edge1.take_calls(), ["start api"]);

    // The running/stopped intent is shared by the service's nodes.
    let (status, body) = h
        .api("POST", "/projects/shop/services/api/stop?node=edge-1")
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(body["error"].as_str().unwrap().contains("shared"), "{body}");
    assert_eq!(h.edge1.take_calls(), Vec::<String>::new());
    let (status, _) = h.api("POST", "/projects/shop/services/api/stop").await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(h.edge1.take_calls(), ["stop api"]);
    assert_eq!(h.edge2.take_calls(), ["stop api"]);
    // Stopping one node of a stopped service is fine; starting one is not.
    let (status, _) = h
        .api("POST", "/projects/shop/services/api/stop?node=edge-2")
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = h
        .api("POST", "/projects/shop/services/api/start?node=edge-2")
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // A node the service is not placed on, an unknown node, a bad name.
    h.app
        .set_node_tags("edge-2", &["staging".to_owned()])
        .await
        .unwrap();
    let (status, body) = h
        .api("POST", "/projects/shop/services/api/start?node=edge-2")
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert!(
        body["error"]
            .as_str()
            .unwrap()
            .contains("not placed on node"),
        "{body}"
    );
    let (status, _) = h
        .api("POST", "/projects/shop/services/api/start?node=edge-9")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = h
        .api("POST", "/projects/shop/services/api/start?node=Bad!")
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    // Placed on edge-1 alone now: its intent can follow that node.
    let (status, _) = h
        .api("POST", "/projects/shop/services/api/start?node=edge-1")
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (_, service) = h.api("GET", "/projects/shop/services/api").await;
    assert_eq!(service["desired_state"], "running");
}

#[tokio::test]
async fn service_reads_need_a_node_when_it_runs_on_several() {
    let h = harness(false).await;
    let api = h.api_ref().await;
    h.edge2
        .health
        .lock()
        .unwrap()
        .push(health_of(api.clone(), HealthState::Unhealthy));
    for uri in [
        "/projects/shop/services/api/metrics",
        "/projects/shop/services/api/health",
    ] {
        let (status, body) = h.api("GET", uri).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
        assert_eq!(
            body["error"],
            "service `api` runs on 2 nodes (edge-1, edge-2): specify a node"
        );
    }
    let (status, series) = h
        .api("GET", "/projects/shop/services/api/metrics?node=edge-1")
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(series["subject"], format!("service:{}", api.id));
    assert_eq!(
        h.edge1.take_calls(),
        [format!("metrics service:{}", api.id)]
    );
    let (_, health) = h
        .api("GET", "/projects/shop/services/api/health?node=edge-2")
        .await;
    assert_eq!(health["state"], "unhealthy");
    assert_eq!(health["monitored"], true);
    let (_, health) = h
        .api("GET", "/projects/shop/services/api/health?node=edge-1")
        .await;
    assert_eq!(health["monitored"], false);
}

#[tokio::test]
async fn a_service_lists_each_node_s_instance() {
    let h = harness(true).await;
    let api = h.api_ref().await;
    h.edge1
        .health
        .lock()
        .unwrap()
        .push(health_of(api.clone(), HealthState::Healthy));
    h.edge2.shed.lock().unwrap().push(api.clone());

    let (status, service) = h.api("GET", "/projects/shop/services/api").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        service["instances"],
        json!([
            { "node": "edge-1", "state": "running", "health": "healthy" },
            { "node": "edge-2", "state": "shed", "health": null },
        ])
    );

    h.edge1.health.lock().unwrap().clear();
    h.edge2.connected.store(false, Ordering::SeqCst);
    let (_, service) = h.api("GET", "/projects/shop/services/api").await;
    assert_eq!(
        service["instances"],
        json!([
            { "node": "edge-1", "state": "unmonitored", "health": null },
            { "node": "edge-2", "state": "offline", "health": null },
        ])
    );
    // Listings and writes do not ask the nodes.
    let (_, list) = h.api("GET", "/projects/shop/services").await;
    assert!(list[0].get("instances").is_none(), "{list}");
}

#[tokio::test]
async fn logs_are_merged_across_nodes_and_tagged() {
    let h = harness(false).await;
    let logs = "/projects/shop/services/api/logs";
    let (status, text) = h.raw("GET", logs, None).await;
    assert_eq!(status, StatusCode::OK);
    let events = sse_events(&text);
    let mut lines: Vec<(String, String)> = events
        .iter()
        .filter(|(name, _)| name == "log")
        .map(|(_, data)| {
            (
                data["node"].as_str().unwrap().to_owned(),
                data["line"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    lines.sort();
    assert_eq!(
        lines,
        [
            ("edge-1".to_owned(), "edge-1 says bye".to_owned()),
            ("edge-1".to_owned(), "edge-1 says hi".to_owned()),
            ("edge-2".to_owned(), "edge-2 says bye".to_owned()),
            ("edge-2".to_owned(), "edge-2 says hi".to_owned()),
        ]
    );
    // Each node's lines keep their order.
    let edge1: Vec<_> = events
        .iter()
        .filter(|(_, data)| data["node"] == "edge-1")
        .map(|(_, data)| data["line"].clone())
        .collect();
    assert_eq!(edge1, [json!("edge-1 says hi"), json!("edge-1 says bye")]);
    assert_eq!(events.last().unwrap().0, "end");

    // One node: only its lines.
    let (_, text) = h.raw("GET", &format!("{logs}?node=edge-2"), None).await;
    let events = sse_events(&text);
    assert_eq!(events.len(), 3, "{events:?}");
    assert!(
        events[..2].iter().all(|(_, data)| data["node"] == "edge-2"),
        "{events:?}"
    );

    // An offline node becomes a notice; the others are still read.
    h.edge2.connected.store(false, Ordering::SeqCst);
    let (status, text) = h.raw("GET", logs, None).await;
    assert_eq!(status, StatusCode::OK);
    let events = sse_events(&text);
    let notice = &events[0].1;
    assert_eq!(notice["node"], "edge-2");
    assert_eq!(notice["stream"], "stderr");
    assert_eq!(
        notice["line"],
        "[zefir] the node is offline: its lines are missing"
    );
    assert_eq!(
        events
            .iter()
            .filter(|(_, data)| data["node"] == "edge-1")
            .count(),
        2
    );
    // Asked alone, an offline node is an error.
    let (status, _) = h.raw("GET", &format!("{logs}?node=edge-2"), None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    h.edge1.connected.store(false, Ordering::SeqCst);
    let (status, _) = h.raw("GET", logs, None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
}
