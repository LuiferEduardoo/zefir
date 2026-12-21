//! Monitor unit tests with in-memory doubles and a manual clock.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::num::{NonZeroU16, NonZeroU32};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use zefir_adapters::sqlite::{
    self, Schema, SqliteInstanceRepository, SqliteMetricRollupRepository,
};
use zefir_domain::monitor::{
    CrashLoopPolicy, HealthState, MetricSubject, MetricsQuery, MonitorEvent, Resolution, names,
};
use zefir_domain::naming::{ResourceNaming, labels};
use zefir_domain::ports::{
    Clock, ContainerEvent, ContainerEventKind, ContainerId, ContainerSpec, ContainerState,
    DiskUsage, HeartbeatPinger, HostMetrics, InstanceRepository, Labels, ManualClock,
    MetricRollupRepository, MetricsError, MetricsSource, NetworkAttachment, NotifyError,
    RestartPolicy,
};
use zefir_domain::{
    EnvVars, Exposure, ImageRef, NodeName, ProbeSpec, Project, ProjectId, ProjectName, ReleaseId,
    Service, ServiceId, ServiceInstance, ServiceName, Timestamp,
};

use super::heartbeat::jittered;
use super::{
    ControlLink, ExternalHeartbeat, Heartbeat, MetricsSnapshot, Monitor, MonitorOptions,
    MonitorPorts, WorkloadSource,
};
use crate::testing::{FakeProber, FakeProxy, FakeRuntime, OpLog};
use crate::{AgentError, ServiceDefinition, ServiceManager};

const START: i64 = 1_800_000_000_000;

#[derive(Default)]
struct Link {
    beats: Mutex<Vec<Heartbeat>>,
    events: Mutex<Vec<MonitorEvent>>,
    snapshots: Mutex<Vec<MetricsSnapshot>>,
}

impl Link {
    fn take_events(&self) -> Vec<MonitorEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

#[async_trait]
impl ControlLink for Link {
    async fn heartbeat(&self, beat: Heartbeat) {
        self.beats.lock().unwrap().push(beat);
    }
    async fn event(&self, _node: &NodeName, event: MonitorEvent) {
        self.events.lock().unwrap().push(event);
    }
    async fn metrics(&self, snapshot: MetricsSnapshot) {
        self.snapshots.lock().unwrap().push(snapshot);
    }
}

#[derive(Default)]
struct Workloads(Mutex<Vec<ServiceDefinition>>);

#[async_trait]
impl WorkloadSource for Workloads {
    async fn services(&self) -> Result<Vec<ServiceDefinition>, AgentError> {
        Ok(self.0.lock().unwrap().clone())
    }
}

struct Host {
    clock: Arc<ManualClock>,
    disk_percent: Mutex<u64>,
}

#[async_trait]
impl MetricsSource for Host {
    async fn host_metrics(&self) -> Result<HostMetrics, MetricsError> {
        let used = *self.disk_percent.lock().unwrap();
        Ok(HostMetrics {
            at: self.clock.now(),
            cpu_percent: 20.0,
            memory_total_bytes: 1_000,
            memory_used_bytes: 500,
            load_average: [0.1, 0.2, 0.3],
            disks: vec![DiskUsage {
                mount: "/".into(),
                total_bytes: 100,
                used_bytes: used,
                available_bytes: 100 - used,
            }],
            network_rx_bytes: 0,
            network_tx_bytes: 0,
            network_rx_bytes_per_sec: 0.0,
            network_tx_bytes_per_sec: 0.0,
        })
    }
}

struct Harness {
    ops: OpLog,
    runtime: Arc<FakeRuntime>,
    prober: Arc<FakeProber>,
    clock: Arc<ManualClock>,
    host: Arc<Host>,
    link: Arc<Link>,
    workloads: Arc<Workloads>,
    instances: Arc<SqliteInstanceRepository>,
    rollups: Arc<SqliteMetricRollupRepository>,
    manager: ServiceManager,
    monitor: Monitor,
}

async fn harness(configure: impl FnOnce(&mut MonitorOptions)) -> Harness {
    let ops = OpLog::default();
    let runtime = Arc::new(FakeRuntime::new(Arc::clone(&ops)));
    let prober = Arc::new(FakeProber::new(runtime.clone()));
    let pool = sqlite::open_in_memory(Schema::Agent).await.unwrap();
    let instances = Arc::new(SqliteInstanceRepository::new(pool.clone()));
    let rollups = Arc::new(SqliteMetricRollupRepository::new(pool));
    let manager = ServiceManager::new(
        runtime.clone(),
        Arc::new(FakeProxy::new(Arc::clone(&ops))),
        instances.clone(),
        ResourceNaming::default(),
    );
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(START)));
    let host = Arc::new(Host {
        clock: clock.clone(),
        disk_percent: Mutex::new(50),
    });
    let link = Arc::new(Link::default());
    let workloads = Arc::new(Workloads::default());
    let mut options = MonitorOptions::new(NodeName::new("local").unwrap());
    configure(&mut options);
    let monitor = Monitor::new(
        manager.clone(),
        MonitorPorts {
            metrics: host.clone(),
            prober: prober.clone(),
            rollups: rollups.clone(),
            clock: clock.clone(),
            workloads: workloads.clone(),
            link: link.clone(),
        },
        options,
    );
    Harness {
        ops,
        runtime,
        prober,
        clock,
        host,
        link,
        workloads,
        instances,
        rollups,
        manager,
        monitor,
    }
}

impl Harness {
    /// Registers a deployed, running public service `shop/<name>` with an HTTP
    /// probe every 5 s (3/3 thresholds).
    async fn deployed(&self, name: &str, image: &str) -> ServiceDefinition {
        let project = Project::new(
            ProjectId::generate(),
            ProjectName::new("shop").unwrap(),
            Timestamp::EPOCH,
        );
        let mut service = Service::new(
            ServiceId::generate(),
            project.id,
            ServiceName::new(name).unwrap(),
            ImageRef::new(image).unwrap(),
            Timestamp::EPOCH,
        );
        service.exposure = Exposure::Public {
            port: NonZeroU16::new(8080).unwrap(),
        };
        service.probe = Some(ProbeSpec::http("/healthz").unwrap());
        let def = ServiceDefinition::new(project, service);
        let container = format!("zefir-shop--{name}-1");
        self.runtime.insert(
            ContainerSpec {
                name: container.clone(),
                image: def.service.image.clone(),
                cmd: None,
                env: EnvVars::new(),
                labels: Labels::from([(labels::SERVICE_ID.to_owned(), def.service.id.to_string())]),
                networks: vec![NetworkAttachment {
                    network: "zefir-p-shop".into(),
                    aliases: vec![],
                }],
                published_ports: vec![],
                mounts: vec![],
                restart_policy: RestartPolicy::UnlessStopped,
                stop_grace: Duration::from_secs(1),
                memory_limit_bytes: None,
            },
            ContainerState::Running,
        );
        self.instances
            .put(&ServiceInstance {
                service_id: def.service.id,
                container,
                release_id: ReleaseId::generate(),
                image: def.service.image.clone(),
                updated_at: Timestamp::EPOCH,
            })
            .await
            .unwrap();
        self.workloads.0.lock().unwrap().push(def.clone());
        def
    }

    async fn probe_rounds(&self, rounds: u32) {
        for _ in 0..rounds {
            self.monitor.check_health().await;
            self.clock.advance(Duration::from_secs(5));
        }
    }

    fn set_unhealthy(&self, image: &str) {
        self.prober
            .unhealthy_images
            .lock()
            .unwrap()
            .insert(image.to_owned());
    }
}

fn health_changes(events: &[MonitorEvent]) -> Vec<(HealthState, HealthState)> {
    events
        .iter()
        .filter_map(|e| match e {
            MonitorEvent::HealthChanged { transition, .. } => {
                Some((transition.from, transition.to))
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn health_follows_probe_thresholds_and_reports_transitions() {
    let h = harness(|_| {}).await;
    let def = h.deployed("api", "acme/api:1").await;

    h.probe_rounds(2).await;
    assert_eq!(h.link.take_events(), vec![]);
    assert_eq!(h.monitor.health()[0].state, HealthState::Unknown);
    h.probe_rounds(1).await;
    assert_eq!(
        health_changes(&h.link.take_events()),
        [(HealthState::Unknown, HealthState::Healthy)]
    );

    // Probes respect the service's interval: a second check within 5 s does not
    // probe again.
    let probes = *h.prober.probes.lock().unwrap();
    h.monitor.check_health().await;
    h.monitor.check_health().await;
    assert_eq!(*h.prober.probes.lock().unwrap(), probes + 1);
    assert_eq!(
        h.monitor.next_probe(def.service.id),
        Some(h.clock.now().saturating_add(Duration::from_secs(5)))
    );
    h.clock.advance(Duration::from_secs(5));

    h.set_unhealthy("acme/api:1");
    h.probe_rounds(2).await;
    assert_eq!(h.link.take_events(), vec![]);
    h.probe_rounds(1).await;
    let events = h.link.take_events();
    assert_eq!(
        health_changes(&events),
        [(HealthState::Healthy, HealthState::Unhealthy)]
    );
    let MonitorEvent::HealthChanged {
        service,
        transition,
    } = &events[0]
    else {
        unreachable!()
    };
    assert_eq!(service.to_string(), "shop/api");
    assert_eq!(transition.reason.as_deref(), Some("503 from /health"));
    let health = h.monitor.health();
    assert_eq!(health[0].state, HealthState::Unhealthy);
    assert_eq!(health[0].consecutive_failures, 3);
    // Auto-restart is off by default.
    assert!(
        !h.ops
            .lock()
            .unwrap()
            .iter()
            .any(|op| op.starts_with("stop"))
    );

    h.prober.unhealthy_images.lock().unwrap().clear();
    h.probe_rounds(3).await;
    assert_eq!(
        health_changes(&h.link.take_events()),
        [(HealthState::Unhealthy, HealthState::Healthy)]
    );
}

#[tokio::test]
async fn skips_stopped_shed_deploying_and_exited_services() {
    let h = harness(|_| {}).await;
    let def = h.deployed("api", "acme/api:1").await;
    h.probe_rounds(3).await;
    assert_eq!(h.monitor.health().len(), 1);

    // Shed: no longer monitored (and no stale state kept).
    h.workloads.0.lock().unwrap()[0].service.shed = true;
    h.probe_rounds(1).await;
    assert_eq!(h.monitor.health(), vec![]);
    h.workloads.0.lock().unwrap()[0].service.shed = false;

    // Mid-deploy: skipped while the guard lives.
    let probes = *h.prober.probes.lock().unwrap();
    {
        let _guard = h.manager.begin_deploy(def.service.id);
        h.probe_rounds(5).await;
    }
    assert_eq!(*h.prober.probes.lock().unwrap(), probes);
    assert_eq!(h.monitor.health(), vec![]);

    // Afterwards it starts over from unknown; an exited container fails probes
    // without reaching the prober.
    h.runtime
        .state
        .lock()
        .unwrap()
        .containers
        .get_mut("zefir-shop--api-1")
        .unwrap()
        .state = ContainerState::Exited;
    h.probe_rounds(3).await;
    assert_eq!(*h.prober.probes.lock().unwrap(), probes);
    let health = h.monitor.health();
    assert_eq!(health[0].state, HealthState::Unhealthy);
    assert_eq!(health[0].last_error.as_deref(), Some("container is exited"));
}

#[tokio::test]
async fn auto_restart_backs_off() {
    let h = harness(|o| {
        o.auto_restart = true;
        o.restart_backoff = Duration::from_secs(30);
    })
    .await;
    h.deployed("api", "acme/api:1").await;
    h.set_unhealthy("acme/api:1");
    h.probe_rounds(3).await;
    let restarts = |events: &[MonitorEvent]| {
        events
            .iter()
            .filter(|e| matches!(e, MonitorEvent::AutoRestarted { error: None, .. }))
            .count()
    };
    let events = h.link.take_events();
    assert_eq!(restarts(&events), 1);
    assert!(
        h.ops
            .lock()
            .unwrap()
            .iter()
            .any(|op| op.starts_with("stop zefir-shop--api-1"))
    );
    // Still failing: the next restart waits for the backoff (30 s, then 60 s).
    h.probe_rounds(5).await;
    assert_eq!(restarts(&h.link.take_events()), 0);
    h.probe_rounds(12).await;
    assert_eq!(restarts(&h.link.take_events()), 1);
    assert_eq!(h.monitor.health()[0].restarts, 2);
}

fn event(
    container: &str,
    kind: ContainerEventKind,
    secs: i64,
    service: &ServiceId,
) -> ContainerEvent {
    ContainerEvent {
        container_id: ContainerId(container.to_owned()),
        name: container.to_owned(),
        kind,
        labels: Labels::from([
            (labels::ROLE.to_owned(), labels::ROLE_SERVICE.to_owned()),
            (labels::SERVICE_ID.to_owned(), service.to_string()),
            (labels::PROJECT.to_owned(), "shop".to_owned()),
            (labels::SERVICE.to_owned(), "api".to_owned()),
        ]),
        at: Timestamp::from_millis(START + secs * 1_000),
    }
}

#[tokio::test]
async fn crash_loops_ignore_expected_exits_and_recover() {
    let h = harness(|o| {
        o.crash_loop = CrashLoopPolicy {
            max_crashes: NonZeroU32::new(3).unwrap(),
            window: Duration::from_secs(60),
        };
    })
    .await;
    let id = ServiceId::generate();
    let die = |s| event("c1", ContainerEventKind::Die { exit_code: Some(1) }, s, &id);

    // Stops and restarts are not crashes.
    for (i, s) in [0, 5, 10, 15].into_iter().enumerate() {
        let kind = if i % 2 == 0 {
            ContainerEventKind::Other("kill".into())
        } else {
            ContainerEventKind::Stop
        };
        assert_eq!(
            h.monitor.handle_container_event(&event("c1", kind, s, &id)),
            vec![]
        );
        assert_eq!(h.monitor.handle_container_event(&die(s)), vec![]);
    }
    // Migration containers and unlabeled containers are ignored.
    let mut migration = die(16);
    migration
        .labels
        .insert(labels::ROLE.to_owned(), labels::ROLE_MIGRATION.to_owned());
    for _ in 0..5 {
        assert_eq!(h.monitor.handle_container_event(&migration), vec![]);
    }

    assert_eq!(h.monitor.handle_container_event(&die(20)), vec![]);
    assert_eq!(h.monitor.handle_container_event(&die(21)), vec![]);
    let started = h.monitor.handle_container_event(&die(22));
    assert!(matches!(
        started.as_slice(),
        [MonitorEvent::CrashLoopStarted { crashes: 3, service, .. }] if service.to_string() == "shop/api"
    ));
    assert_eq!(h.monitor.handle_container_event(&die(23)), vec![]);
    let at = |s: i64| Timestamp::from_millis(START + s * 1_000);
    assert_eq!(h.monitor.tick_crash_loops(at(60)), vec![]);
    assert!(matches!(
        h.monitor.tick_crash_loops(at(83)).as_slice(),
        [MonitorEvent::CrashLoopRecovered { .. }]
    ));
}

#[tokio::test]
async fn metrics_feed_the_ring_rollups_disk_alarm_and_snapshots() {
    let h = harness(|_| {}).await;
    let def = h.deployed("api", "acme/api:1").await;
    // The clock starts on a minute boundary: 12 samples fill one bucket.
    for _ in 0..12 {
        h.monitor.collect_metrics().await;
        h.clock.advance(Duration::from_secs(5));
    }
    assert_eq!(h.link.take_events(), vec![]);
    *h.host.disk_percent.lock().unwrap() = 90;
    h.monitor.collect_metrics().await;
    let events = h.link.take_events();
    assert!(matches!(
        events.as_slice(),
        [MonitorEvent::DiskUsage { raised: true, mount, .. }] if mount == "/"
    ));
    // Hysteresis: 84% is still "full"; 80% clears.
    for percent in [84, 90, 80] {
        h.clock.advance(Duration::from_secs(5));
        *h.host.disk_percent.lock().unwrap() = percent;
        h.monitor.collect_metrics().await;
    }
    assert!(matches!(
        h.link.take_events().as_slice(),
        [MonitorEvent::DiskUsage { raised: false, .. }]
    ));

    let snapshots = h.link.snapshots.lock().unwrap().clone();
    assert_eq!(snapshots.len(), 16);
    assert_eq!(snapshots[0].services.len(), 1);
    assert_eq!(snapshots[0].services[0].0.id, def.service.id);
    assert!(
        (snapshots[0].host.as_ref().unwrap().values[names::CPU_PERCENT] - 20.0).abs()
            < f64::EPSILON
    );

    // The first minute was rolled up and persisted.
    let start = Timestamp::from_millis(START);
    let persisted = h
        .rollups
        .range(MetricSubject::Host, start, h.clock.now())
        .await
        .unwrap();
    let cpu = persisted
        .iter()
        .find(|r| r.metric == names::CPU_PERCENT)
        .unwrap();
    assert_eq!(cpu.bucket_start, start);
    assert_eq!(cpu.value.samples, 12);

    let query = |subject, resolution| MetricsQuery {
        subject,
        from: start,
        to: h.clock.now(),
        resolution,
    };
    let raw = h
        .monitor
        .metrics(query(MetricSubject::Host, None))
        .await
        .unwrap();
    assert_eq!(raw.resolution, Resolution::Raw);
    assert_eq!(raw.points.len(), 16);
    let service = h
        .monitor
        .metrics(query(MetricSubject::Service(def.service.id), None))
        .await
        .unwrap();
    assert_eq!(service.points.len(), 16);
    assert!((service.points[0].values[names::CPU_PERCENT].avg - 12.5).abs() < f64::EPSILON);
    let minute = h
        .monitor
        .metrics(query(MetricSubject::Host, Some(Resolution::Minute)))
        .await
        .unwrap();
    assert_eq!(minute.points.len(), 1);

    // Shutdown flushes the open bucket; retention cleanup deletes old rollups.
    h.monitor.flush_rollups().await;
    assert_eq!(
        h.monitor
            .metrics(query(MetricSubject::Host, Some(Resolution::Minute)))
            .await
            .unwrap()
            .points
            .len(),
        2
    );
    h.clock.advance(Duration::from_mins(7 * 24 * 60 + 1));
    assert!(h.monitor.cleanup().await.unwrap() > 0);
}

#[tokio::test]
async fn heartbeats_carry_the_node_and_time() {
    let h = harness(|_| {}).await;
    h.monitor.heartbeat().await;
    let beats = h.link.beats.lock().unwrap().clone();
    assert_eq!(beats.len(), 1);
    assert_eq!(beats[0].node.as_str(), "local");
    assert_eq!(beats[0].at, Timestamp::from_millis(START));
}

struct Pinger(Mutex<Vec<bool>>);

#[async_trait]
impl HeartbeatPinger for Pinger {
    async fn ping(&self) -> Result<(), NotifyError> {
        if self.0.lock().unwrap().remove(0) {
            Ok(())
        } else {
            Err(NotifyError {
                channel: "heartbeat".into(),
                message: "HTTP 503".into(),
            })
        }
    }
}

#[tokio::test]
async fn external_heartbeat_counts_failures_and_jitters() {
    let pinger = Arc::new(Pinger(Mutex::new(vec![false, false, true])));
    let heartbeat = ExternalHeartbeat::new(pinger, Duration::from_secs(30), Duration::from_secs(3));
    let mut failures = 0;
    assert!(!heartbeat.ping_once(&mut failures).await);
    assert!(!heartbeat.ping_once(&mut failures).await);
    assert_eq!(failures, 2);
    assert!(heartbeat.ping_once(&mut failures).await);
    assert_eq!(failures, 0);

    let interval = Duration::from_secs(30);
    let jitter = Duration::from_secs(3);
    assert_eq!(jittered(interval, jitter, 0), Duration::from_secs(27));
    assert_eq!(jittered(interval, jitter, 6_000), Duration::from_secs(33));
    assert_eq!(jittered(interval, jitter, 6_001), Duration::from_secs(27));
    assert_eq!(
        jittered(Duration::from_secs(1), Duration::from_secs(1), 0),
        Duration::from_secs(1)
    );
}
