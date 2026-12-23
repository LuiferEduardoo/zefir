//! End to end against real Docker and Caddy: three services (tier 1, 2 and 3)
//! behind Caddy, a scripted host metrics source that simulates memory pressure,
//! and the embedded agent's monitor and shedder reporting to the Control Plane,
//! which notifies a Slack channel (a local mock server; nothing leaves the
//! machine).
//!
//! The shedder only ever sees the services of this test's in-memory Control Plane
//! and the pressure comes from the script, never from the real host: no container
//! outside this test's `zefir-test-*` scope can be touched.
//!
//! Run with `cargo test -p zefir-control -- --ignored`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{Request, StatusCode, header};
use axum::routing::post;
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;
use zefir_adapters::caddy::CaddyGateway;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::notify::{DEFAULT_TIMEOUT, HttpNotifier};
use zefir_adapters::probe::NetworkProber;
use zefir_adapters::sqlite::{
    self, Schema, SqliteAlertChannelRepository, SqliteAlertRepository, SqliteApiTokenRepository,
    SqliteAuditRepository, SqliteDeploymentRepository, SqliteDomainRepository,
    SqliteInstanceRepository, SqliteMetricRollupRepository, SqliteNodeRepository,
    SqliteProjectRepository, SqliteReleaseRepository, SqliteSecretRepository,
    SqliteServiceRepository, SqliteSessionRepository, SqliteShedStateRepository,
    SqliteUserRepository, SqliteWebhookRepository,
};
use zefir_adapters::test_support::{TestScope, WHOAMI, https_get, wait_for_https};
use zefir_agent::monitor::{Monitor, MonitorOptions, MonitorPorts};
use zefir_agent::node::NodeOps;
use zefir_agent::shedding::ShedderPorts;
use zefir_agent::{DeployOptions, DeployPorts, Deployer, PullPolicy, ServiceManager, Shedder};
use zefir_control::agent::InProcessAgent;
use zefir_control::app::{
    ControlOptions, ControlPlane, LocalAgent, NewToken, Repositories, RepositoryWorkloads,
};
use zefir_control::http::router;
use zefir_control::monitoring::{
    ChannelConfigInput, ChannelInput, HubOptions, HubPorts, MonitoringHub,
};
use zefir_domain::NodeName;
use zefir_domain::ports::{
    Clock, ContainerRuntime, ContainerState, HostMetrics, Labels, MetricsError, MetricsSource,
    NetworkSpec, ProxyGateway,
};
use zefir_domain::shedding::{ShedPhase, ShedPolicy};

/// Host metrics whose memory usage is set by the test.
struct ScriptedHost {
    memory_percent: Mutex<u64>,
}

#[async_trait]
impl MetricsSource for ScriptedHost {
    async fn host_metrics(&self) -> Result<HostMetrics, MetricsError> {
        Ok(HostMetrics {
            at: SystemClock.now(),
            cpu_percent: 5.0,
            memory_total_bytes: 100,
            memory_used_bytes: *self.memory_percent.lock().unwrap(),
            load_average: [0.1; 3],
            disks: vec![],
            network_rx_bytes: 0,
            network_tx_bytes: 0,
            network_rx_bytes_per_sec: 0.0,
            network_tx_bytes_per_sec: 0.0,
            details: zefir_domain::ports::HostDetails::default(),
        })
    }
}

#[derive(Clone, Default)]
struct Slack(Arc<Mutex<Vec<String>>>);

impl Slack {
    fn any(&self, needle: &str) -> bool {
        self.0.lock().unwrap().iter().any(|m| m.contains(needle))
    }
}

async fn webhook(State(slack): State<Slack>, body: Bytes) -> &'static str {
    slack
        .0
        .lock()
        .unwrap()
        .push(String::from_utf8_lossy(&body).into_owned());
    "ok"
}

async fn mock_slack() -> (Slack, String) {
    let slack = Slack::default();
    let app = Router::new()
        .route("/services/T/B/X", post(webhook))
        .with_state(slack.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/services/T/B/X", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    (slack, url)
}

async fn call(
    app: &Router,
    token: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(format!("/api/v1{uri}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap();
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// Polls `check` every 100 ms for up to `secs` seconds.
async fn eventually(secs: u64, what: &str, mut check: impl AsyncFnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while !check().await {
        assert!(tokio::time::Instant::now() < deadline, "timed out: {what}");
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn host(name: &str) -> String {
    format!("{name}.shed.zefir.test")
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn pressure_sheds_tier_3_behind_a_503_and_relief_restores_it() {
    TestScope::new()
        .run(async |scope| {
            let image = scope.tag_image(WHOAMI, "shed", "v1").await;
            let edge = scope.naming.edge_network();
            scope
                .runtime
                .ensure_network(&NetworkSpec {
                    name: edge.clone(),
                    internal: false,
                    labels: Labels::new(),
                })
                .await
                .unwrap();
            let caddy = scope.start_caddy(&edge).await;
            let gateway = CaddyGateway::new(caddy.gateway_config(&scope.naming)).unwrap();
            gateway.bootstrap().await.unwrap();
            let (slack, slack_url) = mock_slack().await;

            // Control Plane: catalog, alert history and a Slack channel.
            let cp = sqlite::open_in_memory(Schema::Control).await.unwrap();
            let agent_db = sqlite::open_in_memory(Schema::Agent).await.unwrap();
            let key = MasterKey::generate().unwrap();
            let repos = Repositories {
                projects: Arc::new(SqliteProjectRepository::new(cp.clone())),
                services: Arc::new(SqliteServiceRepository::new(cp.clone())),
                domains: Arc::new(SqliteDomainRepository::new(cp.clone())),
                secrets: Arc::new(SqliteSecretRepository::new(cp.clone())),
                registries: Arc::new(zefir_adapters::sqlite::SqliteRegistryCredentialRepository::new(cp.clone())),
                releases: Arc::new(SqliteReleaseRepository::new(cp.clone())),
                deployments: Arc::new(SqliteDeploymentRepository::new(cp.clone())),
                tokens: Arc::new(SqliteApiTokenRepository::new(cp.clone())),
                webhooks: Arc::new(SqliteWebhookRepository::new(cp.clone())),
                users: Arc::new(SqliteUserRepository::new(cp.clone())),
                sessions: Arc::new(SqliteSessionRepository::new(cp.clone())),
                audit: Arc::new(SqliteAuditRepository::new(cp.clone())),
                nodes: Arc::new(SqliteNodeRepository::new(cp.clone())),
            };
            let shutdown = CancellationToken::new();
            let hub = Arc::new(MonitoringHub::new(
                HubPorts {
                    alerts: Arc::new(SqliteAlertRepository::new(cp.clone())),
                    channels: Arc::new(SqliteAlertChannelRepository::new(cp.clone())),
                    cipher: Arc::new(XChaChaCipher::new(key.clone())),
                    notifier: Arc::new(HttpNotifier::new(DEFAULT_TIMEOUT).unwrap()),
                    clock: Arc::new(SystemClock),
                },
                HubOptions::default(),
                shutdown.clone(),
            ));
            hub.create_channel(ChannelInput {
                name: "ops".into(),
                config: ChannelConfigInput::Slack {
                    webhook_url: slack_url,
                },
                enabled: true,
                min_severity: None,
            })
            .await
            .unwrap();

            // The embedded agent: deployer, monitor (scripted host metrics) and
            // shedder with short timings.
            let manager = ServiceManager::new(
                Arc::new(scope.runtime.clone()),
                Arc::new(gateway),
                Arc::new(SqliteInstanceRepository::new(agent_db.clone())),
                scope.naming.clone(),
            );
            let prober = Arc::new(NetworkProber::new().unwrap());
            let deployer = Deployer::new(
                manager.clone(),
                DeployPorts {
                    prober: prober.clone(),
                    cipher: Arc::new(XChaChaCipher::new(key.clone())),
                    releases: repos.releases.clone(),
                    deployments: repos.deployments.clone(),
                    clock: Arc::new(SystemClock),
                },
                DeployOptions {
                    pull_policy: PullPolicy::IfMissing,
                    readiness_timeout: Duration::from_secs(30),
                    probe_interval: Duration::from_millis(200),
                    drain_delay: Duration::from_millis(200),
                    retained_releases: 5,
                },
            );
            let mut policy = ShedPolicy::default();
            policy.expendable.sustain = Duration::from_secs(1);
            policy.normal.sustain = Duration::from_secs(1);
            policy.recovery.sustain = Duration::from_secs(1);
            policy.cooldown = Duration::from_secs(2);
            policy.stagger = Duration::from_secs(1);
            let workloads = Arc::new(RepositoryWorkloads::new(repos.clone()));
            let node = NodeName::new("local").unwrap();
            let shedder = Arc::new(
                Shedder::load(
                    manager.clone(),
                    ShedderPorts {
                        workloads: workloads.clone(),
                        link: hub.clone(),
                        store: Arc::new(SqliteShedStateRepository::new(agent_db.clone())),
                        clock: Arc::new(SystemClock),
                    },
                    node.clone(),
                    policy,
                )
                .await
                .unwrap(),
            );
            let host_metrics = Arc::new(ScriptedHost {
                memory_percent: Mutex::new(40),
            });
            let mut options = MonitorOptions::new(node);
            options.sample_interval = Duration::from_millis(200);
            let monitor = Arc::new(Monitor::new(
                manager.clone(),
                MonitorPorts {
                    metrics: host_metrics.clone(),
                    prober,
                    rollups: Arc::new(SqliteMetricRollupRepository::new(agent_db)),
                    clock: Arc::new(SystemClock),
                    workloads: shedder.workloads(workloads),
                    link: hub.clone(),
                },
                options,
            ));
            let agent = InProcessAgent::new(
                NodeOps::new(deployer, manager)
                    .with_monitor(Arc::clone(&monitor))
                    .with_shedder(Arc::clone(&shedder)),
            );
            let app = Arc::new(
                ControlPlane::new(
                    repos,
                    Arc::new(XChaChaCipher::new(key)),
                    Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
                    Arc::new(SystemClock),
                    ControlOptions::default(),
                )
                .with_monitoring(hub.clone()),
            );
            app.start_fleet(Some(LocalAgent {
                name: NodeName::new("local").unwrap(),
                agent: Arc::new(agent),
            }))
            .await
            .unwrap();
            let (_, token) = app.create_token(NewToken::admin("e2e")).await.unwrap();
            let token = token.to_string();
            let routes = router(app.clone());

            // Three services, one per tier, each deployed behind Caddy.
            let (status, _) = call(
                &routes,
                &token,
                "POST",
                "/projects",
                Some(json!({ "name": "shop" })),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
            for (name, tier) in [
                ("crit", "critical"),
                ("norm", "normal"),
                ("exp", "expendable"),
            ] {
                let (status, body) = call(
                    &routes,
                    &token,
                    "POST",
                    "/projects/shop/services",
                    Some(json!({
                        "name": name,
                        "image": image.as_str(),
                        "tier": tier,
                        "port": 80,
                        "env": { "WHOAMI_NAME": name },
                        "probe": { "kind": "http", "path": "/health", "interval_ms": 1000, "timeout_ms": 500 },
                        "domains": [host(name)],
                    })),
                )
                .await;
                assert_eq!(status, StatusCode::CREATED, "{body}");
                let (status, body) = call(
                    &routes,
                    &token,
                    "POST",
                    &format!("/projects/shop/services/{name}/deployments"),
                    Some(json!({ "image": image.as_str() })),
                )
                .await;
                assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            }
            app.shutdown().await;
            for name in ["crit", "norm", "exp"] {
                wait_for_https(caddy.https_port, &host(name), |s, b| {
                    s == 200 && b.contains(&format!("Name: {name}"))
                })
                .await;
            }
            let container = async |name: &str| {
                scope
                    .runtime
                    .list_containers(&Labels::new())
                    .await
                    .unwrap()
                    .into_iter()
                    .find(|c| c.name.contains(&format!("shop--{name}-")))
                    .unwrap()
            };

            let mut tasks = JoinSet::new();
            monitor.spawn(&mut tasks, &shutdown);
            tasks.spawn(Arc::clone(&shedder).run(monitor.samples(), shutdown.clone()));

            // Pressure: 90 % memory is above the tier 3 trigger (85 %), below the
            // tier 2 one (95 %).
            *host_metrics.memory_percent.lock().unwrap() = 90;
            eventually(30, "tier 3 shed", async || {
                container("exp").await.state == ContainerState::Exited
            })
            .await;
            let (status, _) = wait_for_https(caddy.https_port, &host("exp"), |s, _| s == 503).await;
            assert_eq!(status, 503);
            assert_eq!(container("crit").await.state, ContainerState::Running);
            assert_eq!(container("norm").await.state, ContainerState::Running);
            let (status, body) = https_get(caddy.https_port, &host("crit")).await.unwrap();
            assert_eq!((status, body.contains("Name: crit")), (200, true));

            let (_, status_body) = call(&routes, &token, "GET", "/shedding/status", None).await;
            assert_eq!(status_body["phase"], "shedding_t3", "{status_body}");
            assert_eq!(status_body["shed"][0]["name"], "exp");
            let (_, svc) = call(&routes, &token, "GET", "/projects/shop/services/exp", None).await;
            assert_eq!(svc["shed"], true);
            // A deploy of the shed service is refused instead of resurrecting it.
            let (status, _) = call(
                &routes,
                &token,
                "POST",
                "/projects/shop/services/exp/deployments",
                Some(json!({ "image": image.as_str() })),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT);
            eventually(10, "shedding alert", async || {
                slack.any("Shedding on local: services paused")
            })
            .await;
            assert!(slack.any("shop/exp"));

            // Relief: below the recovery level (65 %). Restored after the calm and
            // the cooldown, then back to Normal.
            *host_metrics.memory_percent.lock().unwrap() = 30;
            eventually(30, "tier 3 restored", async || {
                container("exp").await.state == ContainerState::Running
            })
            .await;
            wait_for_https(caddy.https_port, &host("exp"), |s, b| {
                s == 200 && b.contains("Name: exp")
            })
            .await;
            eventually(30, "shedding ended", async || {
                shedder.status().state.phase == ShedPhase::Normal
            })
            .await;
            eventually(10, "shedding resolved alert", async || {
                slack.any("Shedding on local ended")
            })
            .await;
            assert_eq!(container("crit").await.state, ContainerState::Running);
            assert_eq!(container("norm").await.state, ContainerState::Running);

            shutdown.cancel();
            while tasks.join_next().await.is_some() {}
            let (status, _) = call(&routes, &token, "DELETE", "/projects/shop", None).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
        })
        .await;
}
