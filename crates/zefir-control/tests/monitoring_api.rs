//! Monitoring: alert routing, node liveness, deploy-failure alerts and the
//! monitoring HTTP API (through `tower::ServiceExt::oneshot`), with in-memory
//! SQLite, the real cipher, a recording notifier and a fake agent.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteAlertChannelRepository, SqliteAlertRepository, SqliteApiTokenRepository,
    SqliteAuditRepository, SqliteDeploymentRepository, SqliteDomainRepository,
    SqliteNodeRepository, SqliteProjectRepository, SqliteReleaseRepository, SqliteSecretRepository,
    SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_agent::monitor::{ControlLink, Heartbeat, MetricsSnapshot, ServiceHealth};
use zefir_agent::{AgentError, DeployRequest, ServiceDefinition};
use zefir_control::agent::NodeAgent;
use zefir_control::app::{ControlOptions, ControlPlane, LocalAgent, NewToken, Repositories};
use zefir_control::http::router;
use zefir_control::monitoring::{HubOptions, HubPorts, MonitoringHub};
use zefir_domain::monitor::{
    Aggregate, HealthState, HealthTransition, MetricSeries, MetricsQuery, MonitorEvent, Resolution,
    Sample, SeriesPoint, ServiceRef,
};
use zefir_domain::ports::{
    Clock, DeploymentRepository, ManualClock, NodeRepository as _, Notifier, NotifyError,
    ReleaseRepository,
};
use zefir_domain::{
    Alert, ChannelConfig, Deployment, DeploymentStatus, Node, NodeId, NodeName, ProjectName,
    ServiceId, ServiceName, Timestamp,
};

const NOW: i64 = 1_800_000_000_000;

/// Records every notification; fails for webhook URLs containing `fail`.
#[derive(Default)]
struct RecordingNotifier {
    sent: Mutex<Vec<(ChannelConfig, Alert)>>,
}

impl RecordingNotifier {
    fn titles(&self) -> Vec<String> {
        self.sent
            .lock()
            .unwrap()
            .iter()
            .map(|(_, a)| a.title.clone())
            .collect()
    }
}

#[async_trait]
impl Notifier for RecordingNotifier {
    async fn send(&self, channel: &ChannelConfig, alert: &Alert) -> Result<(), NotifyError> {
        if let ChannelConfig::Slack { webhook_url } = channel
            && webhook_url.contains("fail")
        {
            return Err(NotifyError {
                channel: "slack".into(),
                message: "HTTP 404 Not Found: no_service".into(),
            });
        }
        self.sent
            .lock()
            .unwrap()
            .push((channel.clone(), alert.clone()));
        Ok(())
    }
}

/// Fails deployments (rolling back), and serves canned metrics and health.
struct FakeAgent {
    deployments: Arc<SqliteDeploymentRepository>,
}

#[async_trait]
impl NodeAgent for FakeAgent {
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        let mut deployment = request.deployment;
        let at = Timestamp::from_millis(NOW);
        deployment
            .transition(DeploymentStatus::Pulling, at, None)
            .unwrap();
        deployment
            .transition(
                DeploymentStatus::RollingBack,
                at,
                Some("candidate failed its readiness probes".into()),
            )
            .unwrap();
        deployment
            .transition(DeploymentStatus::Failed, at, None)
            .unwrap();
        self.deployments.update(&deployment).await.unwrap();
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
    async fn metrics(&self, query: MetricsQuery) -> Result<MetricSeries, AgentError> {
        Ok(MetricSeries {
            subject: query.subject,
            resolution: query.resolution.unwrap_or(Resolution::Raw),
            points: vec![SeriesPoint {
                at: query.from,
                values: BTreeMap::from([
                    ("cpu_percent".to_owned(), Aggregate::single(42.0)),
                    ("cpu_iowait_percent".to_owned(), Aggregate::single(3.5)),
                    (
                        "net_rx_bytes_per_sec:eth0".to_owned(),
                        Aggregate::single(2_048.0),
                    ),
                ]),
            }],
        })
    }
    async fn health(&self) -> Result<Vec<ServiceHealth>, AgentError> {
        Ok(vec![ServiceHealth {
            service: ServiceRef {
                id: ServiceId::generate(),
                project: ProjectName::new("other").unwrap(),
                name: ServiceName::new("web").unwrap(),
            },
            state: HealthState::Healthy,
            since: Timestamp::from_millis(NOW),
            last_checked: Some(Timestamp::from_millis(NOW)),
            last_error: None,
            consecutive_failures: 0,
            restarts: 0,
            crash_looping: false,
        }])
    }
}

struct Harness {
    app: Arc<ControlPlane>,
    hub: Arc<MonitoringHub>,
    router: Router,
    clock: Arc<ManualClock>,
    notifier: Arc<RecordingNotifier>,
    pool: sqlite::SqlitePool,
    token: String,
    shutdown: CancellationToken,
}

async fn harness() -> Harness {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let deployments = Arc::new(SqliteDeploymentRepository::new(pool.clone()));
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        registries: Arc::new(
            zefir_adapters::sqlite::SqliteRegistryCredentialRepository::new(pool.clone()),
        ),
        releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
        deployments: deployments.clone(),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
        nodes: Arc::new(SqliteNodeRepository::new(pool.clone())),
    };
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let cipher = Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap()));
    let notifier = Arc::new(RecordingNotifier::default());
    let shutdown = CancellationToken::new();
    let hub = Arc::new(MonitoringHub::new(
        HubPorts {
            alerts: Arc::new(SqliteAlertRepository::new(pool.clone())),
            channels: Arc::new(SqliteAlertChannelRepository::new(pool.clone())),
            cipher: cipher.clone(),
            notifier: notifier.clone(),
            clock: clock.clone(),
        },
        HubOptions {
            local_node: Some(NodeName::new("local").unwrap()),
            policy: zefir_domain::AlertPolicy {
                cooldown: Duration::ZERO,
                ..zefir_domain::AlertPolicy::default()
            },
            ..HubOptions::default()
        },
        shutdown.clone(),
    ));
    let app = Arc::new(
        ControlPlane::new(
            repos,
            cipher,
            Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
            clock.clone(),
            ControlOptions::default(),
        )
        .with_monitoring(hub.clone()),
    );
    app.start_fleet(Some(LocalAgent {
        name: NodeName::new("local").unwrap(),
        agent: Arc::new(FakeAgent { deployments }),
    }))
    .await
    .unwrap();
    let (_, token) = app.create_token(NewToken::admin("tests")).await.unwrap();
    Harness {
        router: router(app.clone()),
        app,
        hub,
        clock,
        notifier,
        pool,
        token: token.to_string(),
        shutdown,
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

    async fn channel(&self, name: &str, config: Value, min_severity: &str) -> String {
        let (status, body) = self
            .api(
                "POST",
                "/alert-channels",
                Some(json!({ "name": name, "config": config, "min_severity": min_severity })),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body["id"].as_str().unwrap().to_owned()
    }
}

fn api_service() -> ServiceRef {
    ServiceRef {
        id: ServiceId::generate(),
        project: ProjectName::new("shop").unwrap(),
        name: ServiceName::new("api").unwrap(),
    }
}

fn health_event(service: &ServiceRef, from: HealthState, to: HealthState) -> MonitorEvent {
    MonitorEvent::HealthChanged {
        service: service.clone(),
        transition: HealthTransition {
            from,
            to,
            at: Timestamp::from_millis(NOW),
            reason: Some("HTTP 500".into()),
        },
    }
}

#[tokio::test]
async fn alert_channels_crud_never_returns_or_stores_credentials() {
    let h = harness().await;
    let id = h
        .channel(
            "ops",
            json!({ "kind": "telegram", "bot_token": "123:SECRET", "chat_id": -100 }),
            "critical",
        )
        .await;
    let (status, list) = h.api("GET", "/alert-channels", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list[0]["kind"], "telegram");
    assert_eq!(list[0]["target"], "chat -100");
    assert_eq!(list[0]["min_severity"], "critical");
    assert!(!list.to_string().contains("SECRET"));

    // Sealed at rest.
    let raw: Vec<u8> = sqlx::query_scalar("SELECT config_ciphertext FROM alert_channels")
        .fetch_one(&h.pool)
        .await
        .unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("SECRET"));

    for bad in [
        json!({ "name": "x", "config": { "kind": "slack", "webhook_url": "http://example.com/x" } }),
        json!({ "name": "", "config": { "kind": "discord", "webhook_url": "https://d.example/x" } }),
        json!({ "name": "y", "config": { "kind": "discord", "webhook_url": "https://d.example/x" }, "min_severity": "urgent" }),
    ] {
        let (status, body) = h.api("POST", "/alert-channels", Some(bad.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad} {body}");
        assert!(!body.to_string().contains("example.com/x"), "{body}");
    }
    let (status, _) = h
        .api(
            "POST",
            "/alert-channels",
            Some(json!({ "name": "ops", "config": { "kind": "slack", "webhook_url": "https://hooks.slack.com/x" } })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, body) = h
        .api(
            "PATCH",
            &format!("/alert-channels/{id}"),
            Some(json!({ "enabled": false, "config": { "kind": "slack", "webhook_url": "https://hooks.slack.com/services/T/B/X" } })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], false);
    assert_eq!(body["kind"], "slack");
    assert_eq!(body["target"], "webhook on hooks.slack.com");
    let (status, body) = h.api("GET", &format!("/alert-channels/{id}"), None).await;
    assert_eq!(
        (status, body["name"].as_str()),
        (StatusCode::OK, Some("ops"))
    );

    // Test notifications go out even through a disabled channel.
    let (status, _) = h
        .api("POST", &format!("/alert-channels/{id}/test"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let sent = h.notifier.sent.lock().unwrap().clone();
    assert_eq!(sent.len(), 1);
    assert!(
        matches!(&sent[0].0, ChannelConfig::Slack { webhook_url } if webhook_url.ends_with("/T/B/X"))
    );

    let failing = h
        .channel(
            "broken",
            json!({ "kind": "slack", "webhook_url": "https://hooks.slack.com/fail" }),
            "info",
        )
        .await;
    let (status, body) = h
        .api("POST", &format!("/alert-channels/{failing}/test"), None)
        .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    assert!(body["error"].as_str().unwrap().contains("404"));

    let (status, _) = h
        .api("DELETE", &format!("/alert-channels/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = h
        .api("DELETE", &format!("/alert-channels/{id}"), None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = h.api("GET", "/alert-channels/not-an-id", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn events_become_deduplicated_alerts_routed_by_severity() {
    let h = harness().await;
    h.channel(
        "critical-only",
        json!({ "kind": "discord", "webhook_url": "https://discord.com/api/webhooks/1/x" }),
        "critical",
    )
    .await;
    h.channel(
        "everything",
        json!({ "kind": "slack", "webhook_url": "https://hooks.slack.com/services/x" }),
        "info",
    )
    .await;
    let node = NodeName::new("local").unwrap();
    let service = api_service();

    h.hub
        .event(
            &node,
            health_event(&service, HealthState::Healthy, HealthState::Unhealthy),
        )
        .await;
    // A duplicate is neither recorded nor notified.
    h.hub
        .event(
            &node,
            health_event(&service, HealthState::Unknown, HealthState::Unhealthy),
        )
        .await;
    assert_eq!(
        h.notifier.titles(),
        ["Service shop/api is down", "Service shop/api is down"]
    );
    let (_, open) = h.api("GET", "/alerts?open=true", None).await;
    assert_eq!(open.as_array().unwrap().len(), 1);
    assert_eq!(open[0]["kind"], "service_down");
    assert_eq!(open[0]["status"], "firing");
    assert_eq!(open[0]["service"]["name"], "api");
    assert_eq!(open[0]["node"], "local");
    assert!(open[0]["notified_at"].is_number());

    // A warning only reaches the channel accepting it.
    h.hub
        .event(
            &node,
            MonitorEvent::DiskUsage {
                mount: "/".into(),
                used_percent: 91.0,
                threshold: 85.0,
                raised: true,
                at: Timestamp::from_millis(NOW),
            },
        )
        .await;
    assert_eq!(h.notifier.titles().len(), 3);

    h.clock.advance(Duration::from_secs(60));
    h.hub
        .event(
            &node,
            health_event(&service, HealthState::Unhealthy, HealthState::Healthy),
        )
        .await;
    assert_eq!(h.notifier.titles().len(), 5);
    assert_eq!(h.notifier.titles()[4], "Service shop/api is healthy again");
    let (_, all) = h.api("GET", "/alerts", None).await;
    assert_eq!(all.as_array().unwrap().len(), 2);
    let down = all
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "service_down")
        .unwrap();
    assert_eq!(down["status"], "resolved");
    let (_, limited) = h.api("GET", "/alerts?limit=1", None).await;
    assert_eq!(limited.as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn lost_heartbeats_raise_and_resolve_an_alert() {
    let h = harness().await;
    h.channel(
        "ops",
        json!({ "kind": "slack", "webhook_url": "https://hooks.slack.com/x" }),
        "info",
    )
    .await;
    let node = NodeName::new("prod-1").unwrap();
    // `GET /nodes` lists the fleet's `nodes` rows, with the hub's view of
    // their heartbeats.
    SqliteNodeRepository::new(h.pool.clone())
        .insert(&Node {
            id: NodeId::generate(),
            name: node.clone(),
            tags: BTreeSet::new(),
            created_at: Timestamp::from_millis(NOW),
        })
        .await
        .unwrap();
    let prod = |nodes: Value| {
        nodes
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["name"] == "prod-1")
            .cloned()
            .unwrap()
    };
    let (_, nodes) = h.api("GET", "/nodes", None).await;
    assert_eq!(prod(nodes)["heartbeat"], Value::Null);
    h.hub
        .heartbeat(Heartbeat {
            node: node.clone(),
            at: h.clock.now(),
        })
        .await;
    h.clock.advance(Duration::from_secs(14));
    h.hub.check_heartbeats().await;
    assert_eq!(h.notifier.titles(), Vec::<String>::new());
    let (_, nodes) = h.api("GET", "/nodes", None).await;
    assert_eq!(prod(nodes)["heartbeat"]["status"], "online");

    h.clock.advance(Duration::from_secs(1));
    h.hub.check_heartbeats().await;
    h.hub.check_heartbeats().await;
    assert_eq!(
        h.notifier.titles(),
        ["Node prod-1 stopped sending heartbeats"]
    );
    let (_, nodes) = h.api("GET", "/nodes", None).await;
    // The local node comes first (by name), connected through its embedded
    // agent.
    assert_eq!(nodes[0]["name"], "local");
    assert_eq!(nodes[0]["connected"], true);
    let prod = prod(nodes);
    assert_eq!(prod["heartbeat"]["status"], "lost");
    // The session status is the Control Plane's, not the hub's.
    assert_eq!(prod["status"], "pending");
    assert_eq!(prod["connected"], false);

    h.hub
        .heartbeat(Heartbeat {
            node,
            at: h.clock.now(),
        })
        .await;
    assert_eq!(
        h.notifier.titles()[1],
        "Node prod-1 is sending heartbeats again"
    );
}

#[tokio::test]
async fn failed_deployments_raise_a_rollback_alert() {
    let h = harness().await;
    h.channel(
        "ops",
        json!({ "kind": "slack", "webhook_url": "https://hooks.slack.com/x" }),
        "info",
    )
    .await;
    let (status, _) = h
        .api("POST", "/projects", Some(json!({ "name": "shop" })))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = h
        .api(
            "POST",
            "/projects/shop/services",
            Some(json!({ "name": "api", "image": "acme/api:1", "port": 8080 })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _) = h
        .api(
            "POST",
            "/projects/shop/services/api/deployments",
            Some(json!({ "image": "acme/api:2" })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    h.app.shutdown().await;
    // First deployment: nothing was live, so it is a plain failure.
    let (_, alerts) = h.api("GET", "/alerts", None).await;
    assert_eq!(alerts[0]["kind"], "deploy_failed");
    assert_eq!(alerts[0]["severity"], "critical");
    assert_eq!(alerts[0]["node"], "local");
    assert!(
        alerts[0]["message"]
            .as_str()
            .unwrap()
            .contains("candidate failed its readiness probes")
    );
    // One-off alerts are never open.
    let (_, open) = h.api("GET", "/alerts?open=true", None).await;
    assert_eq!(open, json!([]));

    // With a live release, the failure is a rollback.
    let service = h.app.service("shop", "api").await.unwrap().0;
    let release = SqliteReleaseRepository::new(h.pool.clone());
    let live = zefir_domain::Release::new(
        zefir_domain::ReleaseId::generate(),
        service.id,
        zefir_domain::ImageRef::new("acme/api:1").unwrap(),
        Timestamp::from_millis(NOW),
    );
    release.insert(&live).await.unwrap();
    release
        .mark_deployed(live.id, None, Timestamp::from_millis(NOW))
        .await
        .unwrap();
    let (status, _) = h
        .api(
            "POST",
            "/projects/shop/services/api/deployments",
            Some(json!({ "image": "acme/api:3" })),
        )
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    h.app.shutdown().await;
    let (_, alerts) = h.api("GET", "/alerts", None).await;
    assert_eq!(alerts[0]["kind"], "deploy_rolled_back");
    assert!(
        alerts[0]["message"]
            .as_str()
            .unwrap()
            .contains("previous release keeps serving")
    );
    assert_eq!(h.notifier.titles().len(), 2);
}

#[tokio::test]
async fn metrics_and_health_come_from_the_agent() {
    let h = harness().await;
    let (status, body) = h
        .api("GET", "/metrics/host?from=1000&to=2000&resolution=1m", None)
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["subject"], "host");
    assert_eq!(body["resolution"], "1m");
    assert_eq!(body["points"][0]["at"], 1000);
    assert_eq!(body["points"][0]["values"]["cpu_percent"]["avg"], 42.0);
    // Series are name-keyed: finer-grained ones pass through unchanged.
    assert_eq!(
        body["points"][0]["values"]["cpu_iowait_percent"]["avg"],
        3.5
    );
    assert_eq!(
        body["points"][0]["values"]["net_rx_bytes_per_sec:eth0"]["max"],
        2_048.0
    );

    let (status, body) = h.api("GET", "/metrics/host", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["points"][0]["at"], NOW - 15 * 60 * 1_000);

    for bad in [
        "/metrics/host?from=2000&to=1000",
        "/metrics/host?resolution=5m",
        "/metrics/host?from=0&to=999999999999",
        "/metrics/host?unknown=1",
    ] {
        let (status, _) = h.api("GET", bad, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }

    h.api("POST", "/projects", Some(json!({ "name": "shop" })))
        .await;
    h.api(
        "POST",
        "/projects/shop/services",
        Some(json!({ "name": "api", "image": "acme/api:1", "port": 8080 })),
    )
    .await;
    let (status, body) = h
        .api("GET", "/projects/shop/services/api/metrics", None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["subject"].as_str().unwrap().starts_with("service:"));
    let (status, _) = h
        .api("GET", "/projects/shop/services/nope/metrics", None)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = h.api("GET", "/health", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body[0]["state"], "healthy");
    assert_eq!(body[0]["service"]["project"], "other");
    let (_, body) = h
        .api("GET", "/projects/shop/services/api/health", None)
        .await;
    assert_eq!(body, json!({ "state": "unknown", "monitored": false }));
}

#[tokio::test]
async fn monitoring_endpoints_need_monitoring_and_a_token() {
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
    let (_, token) = app.create_token(NewToken::admin("t")).await.unwrap();
    let router = router(app);
    for uri in [
        "/api/v1/alerts",
        "/api/v1/alert-channels",
        "/api/v1/events",
        "/api/v1/health",
        "/api/v1/metrics/host",
    ] {
        let unauthenticated = router
            .clone()
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(unauthenticated.status(), StatusCode::UNAUTHORIZED, "{uri}");
        let response = router
            .clone()
            .oneshot(
                Request::get(uri)
                    .header(header::AUTHORIZATION, format!("Bearer {}", token.as_str()))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE, "{uri}");
    }
}

#[tokio::test]
async fn live_events_stream_as_server_sent_events() {
    let h = harness().await;
    let response = h
        .router
        .clone()
        .oneshot(
            Request::get("/api/v1/events")
                .header(header::AUTHORIZATION, format!("Bearer {}", h.token))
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
    let mut body = response.into_body();

    let node = NodeName::new("local").unwrap();
    let service = api_service();
    h.hub
        .metrics(MetricsSnapshot {
            node: node.clone(),
            at: Timestamp::from_millis(NOW),
            host: Some(Sample {
                at: Timestamp::from_millis(NOW),
                values: BTreeMap::from([("cpu_percent".to_owned(), 12.5)]),
            }),
            services: vec![],
        })
        .await;
    h.hub
        .event(
            &node,
            health_event(&service, HealthState::Healthy, HealthState::Unhealthy),
        )
        .await;

    let mut text = String::new();
    while !text.contains("event: alert") {
        let frame = tokio::time::timeout(Duration::from_secs(5), body.frame())
            .await
            .expect("an event")
            .unwrap()
            .unwrap();
        if let Ok(data) = frame.into_data() {
            text.push_str(&String::from_utf8_lossy(&data));
        }
    }
    let events: Vec<(String, Value)> = text
        .split("\n\n")
        .filter_map(|chunk| {
            let name = chunk.lines().find_map(|l| l.strip_prefix("event: "))?;
            let data = chunk.lines().find_map(|l| l.strip_prefix("data: "))?;
            Some((name.to_owned(), serde_json::from_str(data).unwrap()))
        })
        .collect();
    assert_eq!(events[0].0, "metrics");
    assert_eq!(events[0].1["host"]["cpu_percent"], 12.5);
    assert_eq!(events[0].1["node"], "local");
    assert_eq!(events[1].0, "health_changed");
    assert_eq!(events[1].1["to"], "unhealthy");
    assert_eq!(events[1].1["service"]["name"], "api");
    assert_eq!(events[2].0, "alert");
    assert_eq!(events[2].1["kind"], "service_down");
    assert_eq!(events[2].1["status"], "firing");

    // Shutdown ends the stream.
    h.shutdown.cancel();
    let end = tokio::time::timeout(Duration::from_secs(5), async {
        while body.frame().await.is_some() {}
    })
    .await;
    assert!(end.is_ok());
}
