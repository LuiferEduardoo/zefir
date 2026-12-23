//! End to end against real Docker: the embedded agent's health monitor notices a
//! service that starts answering `500`, and the Control Plane notifies a Slack
//! channel (a local mock server; nothing leaves the machine).
//!
//! Run with `cargo test -p zefir-control -- --ignored`. Every Docker resource is
//! scoped to a `zefir-test-*` prefix and labeled `dev.zefir.test=true`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::State;
use axum::routing::post;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zefir_adapters::caddy::{AdminEndpoint, CaddyConfig, CaddyGateway};
use zefir_adapters::clock::SystemClock;
use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::host::ProcHostMetrics;
use zefir_adapters::notify::{DEFAULT_TIMEOUT, HttpNotifier};
use zefir_adapters::probe::NetworkProber;
use zefir_adapters::sqlite::{
    self, Schema, SqliteAlertChannelRepository, SqliteAlertRepository, SqliteApiTokenRepository,
    SqliteAuditRepository, SqliteDeploymentRepository, SqliteDomainRepository,
    SqliteInstanceRepository, SqliteMetricRollupRepository, SqliteNodeRepository,
    SqliteProjectRepository, SqliteReleaseRepository, SqliteSecretRepository,
    SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_adapters::test_support::TestScope;
use zefir_agent::ServiceManager;
use zefir_agent::monitor::{Monitor, MonitorOptions, MonitorPorts};
use zefir_control::app::{Repositories, RepositoryWorkloads};
use zefir_control::monitoring::{
    ChannelConfigInput, ChannelInput, HubOptions, HubPorts, MonitoringHub,
};
use zefir_domain::naming::labels;
use zefir_domain::ports::{
    AlertQuery, ContainerRuntime, ContainerSpec, InstanceRepository, Labels, NetworkAttachment,
    NetworkSpec, RestartPolicy,
};
use zefir_domain::{
    EnvVars, Exposure, ImageRef, NodeName, ProbeSpec, Project, ProjectId, ProjectName, ReleaseId,
    Service, ServiceId, ServiceInstance, ServiceName, Timestamp,
};

const BUSYBOX: &str = "busybox:latest";

/// An HTTP server whose health CGI answers 200 for a few seconds, then 500.
/// busybox httpd maps the CGI `Status:` header to the response status.
const SCRIPT: &str = r"mkdir -p /www/cgi-bin
cat > /www/cgi-bin/health <<'EOS'
#!/bin/sh
if [ -f /tmp/fail ]; then
  printf 'Status: 500 Internal Server Error\r\nContent-Type: text/plain\r\n\r\ndown\n'
else
  printf 'Content-Type: text/plain\r\n\r\nok\n'
fi
EOS
chmod +x /www/cgi-bin/health
(sleep 6; touch /tmp/fail) &
exec httpd -f -p 8080 -h /www";

#[derive(Clone, Default)]
struct Slack(Arc<Mutex<Vec<String>>>);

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

#[tokio::test]
#[ignore = "requires Docker"]
async fn an_unhealthy_service_notifies_slack() {
    TestScope::new()
        .run(async |scope| {
            scope.ensure_image(BUSYBOX).await;
            let (slack, slack_url) = mock_slack().await;

            // Control Plane: catalog, alert history and a Slack channel.
            let cp = sqlite::open_in_memory(Schema::Control).await.unwrap();
            let repos = Repositories {
                projects: Arc::new(SqliteProjectRepository::new(cp.clone())),
                services: Arc::new(SqliteServiceRepository::new(cp.clone())),
                domains: Arc::new(SqliteDomainRepository::new(cp.clone())),
                secrets: Arc::new(SqliteSecretRepository::new(cp.clone())),
                registries: Arc::new(
                    zefir_adapters::sqlite::SqliteRegistryCredentialRepository::new(cp.clone()),
                ),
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
                    cipher: Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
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

            let project = Project::new(
                ProjectId::generate(),
                ProjectName::new("shop").unwrap(),
                Timestamp::EPOCH,
            );
            repos.projects.insert(&project).await.unwrap();
            let mut service = Service::new(
                ServiceId::generate(),
                project.id,
                ServiceName::new("api").unwrap(),
                ImageRef::new(BUSYBOX).unwrap(),
                Timestamp::EPOCH,
            );
            service.exposure = Exposure::Public {
                port: std::num::NonZeroU16::new(8080).unwrap(),
            };
            let mut probe = ProbeSpec::http("/cgi-bin/health").unwrap();
            probe.interval = Duration::from_millis(500);
            probe.timeout = Duration::from_millis(400);
            probe.healthy_threshold = std::num::NonZeroU32::new(2).unwrap();
            probe.unhealthy_threshold = std::num::NonZeroU32::new(2).unwrap();
            service.probe = Some(probe);
            repos.services.insert(&service).await.unwrap();

            // The service's container, as a deployment would have left it.
            let network = scope.naming.project_network(&project.name);
            scope
                .runtime
                .ensure_network(&NetworkSpec {
                    name: network.clone(),
                    internal: false,
                    labels: Labels::new(),
                })
                .await
                .unwrap();
            let container = scope.name("api");
            scope
                .runtime
                .create_container(&ContainerSpec {
                    name: container.clone(),
                    image: service.image.clone(),
                    cmd: Some(vec!["sh".into(), "-c".into(), SCRIPT.into()]),
                    env: EnvVars::new(),
                    labels: Labels::from([
                        (labels::ROLE.to_owned(), labels::ROLE_SERVICE.to_owned()),
                        (labels::SERVICE_ID.to_owned(), service.id.to_string()),
                        (labels::PROJECT.to_owned(), "shop".to_owned()),
                        (labels::SERVICE.to_owned(), "api".to_owned()),
                    ]),
                    networks: vec![NetworkAttachment {
                        network,
                        aliases: vec![],
                    }],
                    published_ports: vec![],
                    mounts: vec![],
                    volumes: vec![],
                    restart_policy: RestartPolicy::No,
                    stop_grace: Duration::from_secs(1),
                    memory_limit_bytes: None,
                })
                .await
                .unwrap();
            scope.runtime.start_container(&container).await.unwrap();

            // The embedded agent's monitor, reporting to the hub in-process.
            let agent_db = sqlite::open_in_memory(Schema::Agent).await.unwrap();
            let instances = Arc::new(SqliteInstanceRepository::new(agent_db.clone()));
            instances
                .put(&ServiceInstance {
                    service_id: service.id,
                    container,
                    release_id: ReleaseId::generate(),
                    image: service.image.clone(),
                    updated_at: Timestamp::EPOCH,
                })
                .await
                .unwrap();
            // Never contacted: only automatic restarts would touch routes.
            let gateway = CaddyGateway::new(CaddyConfig::new(
                AdminEndpoint::Unix(PathBuf::from("/nonexistent/caddy.sock")),
                scope.naming.route_prefix(),
            ))
            .unwrap();
            let manager = ServiceManager::new(
                Arc::new(scope.runtime.clone()),
                Arc::new(gateway),
                instances,
                scope.naming.clone(),
            );
            let mut options = MonitorOptions::new(NodeName::new("local").unwrap());
            options.health_tick = Duration::from_millis(100);
            let monitor = Arc::new(Monitor::new(
                manager,
                MonitorPorts {
                    metrics: Arc::new(ProcHostMetrics::new(
                        "/proc",
                        vec!["/".to_owned()],
                        Arc::new(SystemClock),
                    )),
                    prober: Arc::new(NetworkProber::new().unwrap()),
                    rollups: Arc::new(SqliteMetricRollupRepository::new(agent_db)),
                    clock: Arc::new(SystemClock),
                    workloads: Arc::new(RepositoryWorkloads::new(repos.clone())),
                    link: hub.clone(),
                },
                options,
            ));
            let mut tasks = JoinSet::new();
            monitor.spawn(&mut tasks, &shutdown);

            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            let mut was_healthy = false;
            loop {
                was_healthy |= monitor
                    .health()
                    .iter()
                    .any(|h| h.state == zefir_domain::monitor::HealthState::Healthy);
                if slack
                    .0
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|m| m.contains("is down"))
                {
                    break;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "no alert reached Slack; health: {:?}",
                    monitor.health()
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            assert!(was_healthy, "the service was healthy before failing");
            let messages = slack.0.lock().unwrap().clone();
            let down: serde_json::Value =
                serde_json::from_str(messages.iter().find(|m| m.contains("is down")).unwrap())
                    .unwrap();
            assert_eq!(down["text"], "[CRITICAL] Service shop/api is down");
            assert!(
                down["attachments"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("500"),
                "{down}"
            );
            let open = hub
                .alerts(AlertQuery {
                    limit: 10,
                    before: None,
                    open_only: true,
                })
                .await
                .unwrap();
            assert_eq!(open.len(), 1);
            assert_eq!(open[0].alert.kind.as_str(), "service_down");
            assert!(open[0].notified_at.is_some());

            shutdown.cancel();
            while tasks.join_next().await.is_some() {}
        })
        .await;
}
