//! Monitoring against real Docker: container stats and crash-loop detection from
//! the Docker event stream.
//!
//! Run with `cargo test -p zefir-agent -- --ignored`. Every resource is scoped to a
//! `zefir-test-*` prefix and labeled `dev.zefir.test=true`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::num::NonZeroU32;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::host::ProcHostMetrics;
use zefir_adapters::probe::NetworkProber;
use zefir_adapters::sqlite::{
    self, Schema, SqliteInstanceRepository, SqliteMetricRollupRepository,
};
use zefir_adapters::test_support::TestScope;
use zefir_agent::monitor::{
    ControlLink, Heartbeat, MetricsSnapshot, Monitor, MonitorOptions, MonitorPorts, WorkloadSource,
};
use zefir_agent::{AgentError, ServiceDefinition, ServiceManager};
use zefir_domain::monitor::{CrashLoopPolicy, MonitorEvent, names};
use zefir_domain::naming::labels;
use zefir_domain::ports::{
    ContainerRuntime, ContainerSpec, InstanceRepository, Labels, MockProxyGateway,
    NetworkAttachment, NetworkSpec, RestartPolicy,
};
use zefir_domain::{
    EnvVars, ImageRef, NodeName, Project, ProjectId, ProjectName, ReleaseId, Service, ServiceId,
    ServiceInstance, ServiceName, Timestamp,
};

const BUSYBOX: &str = "busybox:latest";

#[derive(Default)]
struct Link {
    events: Mutex<Vec<MonitorEvent>>,
    snapshots: Mutex<Vec<MetricsSnapshot>>,
}

#[async_trait]
impl ControlLink for Link {
    async fn heartbeat(&self, _beat: Heartbeat) {}
    async fn event(&self, _node: &NodeName, event: MonitorEvent) {
        self.events.lock().unwrap().push(event);
    }
    async fn metrics(&self, snapshot: MetricsSnapshot) {
        self.snapshots.lock().unwrap().push(snapshot);
    }
}

struct Workloads(Vec<ServiceDefinition>);

#[async_trait]
impl WorkloadSource for Workloads {
    async fn services(&self) -> Result<Vec<ServiceDefinition>, AgentError> {
        Ok(self.0.clone())
    }
}

fn definition(name: &str) -> ServiceDefinition {
    let project = Project::new(
        ProjectId::generate(),
        ProjectName::new("shop").unwrap(),
        Timestamp::EPOCH,
    );
    let service = Service::new(
        ServiceId::generate(),
        project.id,
        ServiceName::new(name).unwrap(),
        ImageRef::new(BUSYBOX).unwrap(),
        Timestamp::EPOCH,
    );
    ServiceDefinition::new(project, service)
}

/// Creates and starts a service-labeled busybox container running `script`.
async fn start(scope: &TestScope, def: &ServiceDefinition, script: &str) -> String {
    scope.ensure_image(BUSYBOX).await;
    let network = scope.name("net");
    scope
        .runtime
        .ensure_network(&NetworkSpec {
            name: network.clone(),
            internal: false,
            labels: Labels::new(),
        })
        .await
        .unwrap();
    let name = scope.name(def.service.name.as_str());
    scope
        .runtime
        .create_container(&ContainerSpec {
            name: name.clone(),
            image: def.service.image.clone(),
            cmd: Some(vec!["sh".into(), "-c".into(), script.into()]),
            env: EnvVars::new(),
            labels: Labels::from([
                (labels::ROLE.to_owned(), labels::ROLE_SERVICE.to_owned()),
                (labels::SERVICE_ID.to_owned(), def.service.id.to_string()),
                (labels::PROJECT.to_owned(), def.project.name.to_string()),
                (labels::SERVICE.to_owned(), def.service.name.to_string()),
            ]),
            networks: vec![NetworkAttachment {
                network,
                aliases: vec![],
            }],
            published_ports: vec![],
            mounts: vec![],
            volumes: vec![],
            restart_policy: RestartPolicy::UnlessStopped,
            stop_grace: Duration::from_secs(1),
            memory_limit_bytes: Some(64 * 1024 * 1024),
        })
        .await
        .unwrap();
    scope.runtime.start_container(&name).await.unwrap();
    name
}

async fn monitor(
    scope: &TestScope,
    defs: Vec<ServiceDefinition>,
    configure: impl FnOnce(&mut MonitorOptions),
) -> (Arc<Monitor>, Arc<Link>, Arc<SqliteInstanceRepository>) {
    let pool = sqlite::open_in_memory(Schema::Agent).await.unwrap();
    let instances = Arc::new(SqliteInstanceRepository::new(pool.clone()));
    let manager = ServiceManager::new(
        Arc::new(scope.runtime.clone()),
        Arc::new(MockProxyGateway::new()),
        instances.clone(),
        scope.naming.clone(),
    );
    let link = Arc::new(Link::default());
    let mut options = MonitorOptions::new(NodeName::new("local").unwrap());
    configure(&mut options);
    let monitor = Monitor::new(
        manager,
        MonitorPorts {
            metrics: Arc::new(ProcHostMetrics::new(
                "/proc",
                vec!["/".to_owned()],
                Arc::new(SystemClock),
            )),
            prober: Arc::new(NetworkProber::new().unwrap()),
            rollups: Arc::new(SqliteMetricRollupRepository::new(pool)),
            clock: Arc::new(SystemClock),
            workloads: Arc::new(Workloads(defs)),
            link: link.clone(),
        },
        options,
    );
    (Arc::new(monitor), link, instances)
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn collects_container_stats_of_live_services() {
    TestScope::new()
        .run(async |scope| {
            let def = definition("stats");
            let container = start(scope, &def, "sleep 600").await;
            let (monitor, link, instances) = monitor(scope, vec![def.clone()], |_| {}).await;
            instances
                .put(&ServiceInstance {
                    service_id: def.service.id,
                    container,
                    release_id: ReleaseId::generate(),
                    image: def.service.image.clone(),
                    updated_at: Timestamp::EPOCH,
                })
                .await
                .unwrap();
            monitor.collect_metrics().await;
            let snapshot = link.snapshots.lock().unwrap()[0].clone();
            let host = snapshot.host.unwrap();
            assert!(host.values[names::MEMORY_TOTAL_BYTES] > 0.0);
            assert_eq!(snapshot.services.len(), 1);
            let (service, sample) = &snapshot.services[0];
            assert_eq!(service.id, def.service.id);
            assert!(sample.values[names::MEMORY_USAGE_BYTES] > 0.0);
            let limit = f64::from(64 * 1024 * 1024);
            assert!((sample.values[names::MEMORY_LIMIT_BYTES] - limit).abs() < 1.0);
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn detects_a_crash_looping_container_from_docker_events() {
    TestScope::new()
        .run(async |scope| {
            let def = definition("crashy");
            let (monitor, link, _) = monitor(scope, vec![], |o| {
                o.crash_loop = CrashLoopPolicy {
                    max_crashes: NonZeroU32::new(4).unwrap(),
                    window: Duration::from_secs(120),
                };
            })
            .await;
            let cancel = CancellationToken::new();
            let mut tasks = JoinSet::new();
            monitor.spawn(&mut tasks, &cancel);
            // Let the event subscription start before the first crash.
            tokio::time::sleep(Duration::from_millis(500)).await;
            start(scope, &def, "sleep 0.3; exit 3").await;

            let deadline = tokio::time::Instant::now() + Duration::from_secs(60);
            let detected = loop {
                let found = link.events.lock().unwrap().iter().find_map(|e| match e {
                    MonitorEvent::CrashLoopStarted {
                        service, crashes, ..
                    } => Some((service.clone(), *crashes)),
                    _ => None,
                });
                if let Some(found) = found {
                    break found;
                }
                assert!(
                    tokio::time::Instant::now() < deadline,
                    "no crash loop detected"
                );
                tokio::time::sleep(Duration::from_millis(200)).await;
            };
            assert_eq!(detected.0.id, def.service.id);
            assert_eq!(detected.1, 4);
            cancel.cancel();
            while tasks.join_next().await.is_some() {}
        })
        .await;
}
