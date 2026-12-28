//! Shedder tests with in-memory doubles, a real agent database and a manual clock.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use zefir_adapters::sqlite::{
    self, Schema, SqliteInstanceRepository, SqliteMetricRollupRepository, SqlitePool,
    SqliteShedStateRepository,
};
use zefir_domain::monitor::{MonitorEvent, Sample, names};
use zefir_domain::naming::{ResourceNaming, labels};
use zefir_domain::ports::{
    Clock, ContainerSpec, ContainerState, HostMetrics, InstanceRepository, Labels, ManualClock,
    MetricsError, MetricsSource, NetworkAttachment, RestartPolicy, RouteTarget,
    ShedStateRepository,
};
use zefir_domain::shedding::{ShedActionKind, ShedPhase, ShedPolicy};
use zefir_domain::{
    DesiredState, DomainId, EnvVars, Exposure, Hostname, ImageRef, NodeName, ProbeSpec, Project,
    ProjectId, ProjectName, ReleaseId, Service, ServiceDomain, ServiceId, ServiceInstance,
    ServiceName, Tier, Timestamp,
};

use super::{PolicySource, Shedder, ShedderPorts};
use crate::monitor::{
    ControlLink, Heartbeat, MetricsSnapshot, Monitor, MonitorOptions, MonitorPorts,
};
use crate::testing::{FakeProber, FakeProxy, FakeRuntime, FakeWorkloads as Workloads, OpLog};
use crate::{AgentError, ServiceDefinition, ServiceManager};

const START: i64 = 1_800_000_000_000;

#[derive(Default)]
struct Link(Mutex<Vec<MonitorEvent>>);

impl Link {
    fn shedding(&self) -> Vec<(bool, Vec<String>)> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                MonitorEvent::Shedding {
                    active, services, ..
                } => Some((
                    *active,
                    services.iter().map(|s| s.name.to_string()).collect(),
                )),
                _ => None,
            })
            .collect()
    }
}

#[async_trait]
impl ControlLink for Link {
    async fn heartbeat(&self, _beat: Heartbeat) {}
    async fn event(&self, _node: &NodeName, event: MonitorEvent) {
        self.0.lock().unwrap().push(event);
    }
    async fn metrics(&self, _snapshot: MetricsSnapshot) {}
}

/// Short durations: trigger after 10 s, recover after 20 s calm, 30 s cooldown,
/// one restore every 5 s.
fn policy() -> ShedPolicy {
    let mut p = ShedPolicy::default();
    p.expendable.sustain = Duration::from_secs(10);
    p.normal.sustain = Duration::from_secs(10);
    p.recovery.sustain = Duration::from_secs(20);
    p.cooldown = Duration::from_secs(30);
    p.stagger = Duration::from_secs(5);
    p
}

struct Harness {
    ops: OpLog,
    runtime: Arc<FakeRuntime>,
    proxy: Arc<FakeProxy>,
    clock: Arc<ManualClock>,
    link: Arc<Link>,
    workloads: Arc<Workloads>,
    instances: Arc<SqliteInstanceRepository>,
    pool: SqlitePool,
    manager: ServiceManager,
    shedder: Arc<Shedder>,
    /// Memory usage reported for each service's container.
    memory: Mutex<BTreeMap<ServiceId, f64>>,
}

async fn load(
    manager: &ServiceManager,
    workloads: &Arc<Workloads>,
    link: &Arc<Link>,
    pool: &SqlitePool,
    clock: &Arc<ManualClock>,
) -> Arc<Shedder> {
    Arc::new(
        Shedder::load(
            manager.clone(),
            ShedderPorts {
                workloads: workloads.clone(),
                link: link.clone(),
                store: Arc::new(SqliteShedStateRepository::new(pool.clone())),
                clock: clock.clone(),
            },
            NodeName::new("local").unwrap(),
            policy(),
        )
        .await
        .unwrap(),
    )
}

/// A second shedder on the same database (an agent restart).
async fn shedder_on(h: &Harness) -> Arc<Shedder> {
    load(&h.manager, &h.workloads, &h.link, &h.pool, &h.clock).await
}

async fn harness() -> Harness {
    let ops = OpLog::default();
    let runtime = Arc::new(FakeRuntime::new(Arc::clone(&ops)));
    let proxy = Arc::new(FakeProxy::new(Arc::clone(&ops)));
    let pool = sqlite::open_in_memory(Schema::Agent).await.unwrap();
    let instances = Arc::new(SqliteInstanceRepository::new(pool.clone()));
    let manager = ServiceManager::new(
        runtime.clone(),
        proxy.clone(),
        instances.clone(),
        ResourceNaming::default(),
    );
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(START)));
    let link = Arc::new(Link::default());
    let workloads = Arc::new(Workloads::default());
    let shedder = load(&manager, &workloads, &link, &pool, &clock).await;
    Harness {
        ops,
        runtime,
        proxy,
        clock,
        link,
        workloads,
        instances,
        pool,
        manager,
        shedder,
        memory: Mutex::default(),
    }
}

impl Harness {
    /// A deployed, running public service `shop/<name>` routed at
    /// `<name>.example.com`, using `memory` bytes.
    async fn deployed(&self, name: &str, tier: Tier, memory: f64) -> ServiceDefinition {
        let project = Project::new(
            ProjectId::generate(),
            ProjectName::new("shop").unwrap(),
            Timestamp::EPOCH,
        );
        let mut service = Service::new(
            ServiceId::generate(),
            project.id,
            ServiceName::new(name).unwrap(),
            ImageRef::new("traefik/whoami").unwrap(),
            Timestamp::EPOCH,
        );
        service.tier = tier;
        service.exposure = Exposure::Public {
            port: NonZeroU16::new(80).unwrap(),
        };
        service.probe = Some(ProbeSpec::http("/").unwrap());
        service.stop_grace = Duration::from_secs(3);
        let mut def = ServiceDefinition::new(project, service);
        def.domains.push(ServiceDomain {
            id: DomainId::generate(),
            service_id: def.service.id,
            hostname: Hostname::new(format!("{name}.example.com")).unwrap(),
            path: None,
            created_at: Timestamp::EPOCH,
        });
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
                volumes: vec![],
                restart_policy: RestartPolicy::UnlessStopped,
                stop_grace: Duration::from_secs(3),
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
        self.manager.sync_route(&def).await.unwrap();
        self.workloads.0.lock().unwrap().push(def.clone());
        self.memory.lock().unwrap().insert(def.service.id, memory);
        def
    }

    fn snapshot(&self, memory_percent: f64) -> MetricsSnapshot {
        let now = self.clock.now();
        let services = self
            .workloads
            .0
            .lock()
            .unwrap()
            .iter()
            .map(|def| {
                let bytes = self.memory.lock().unwrap()[&def.service.id];
                (
                    super::service_ref(def),
                    Sample {
                        at: now,
                        values: [(names::MEMORY_USAGE_BYTES.to_owned(), bytes)].into(),
                    },
                )
            })
            .collect();
        MetricsSnapshot {
            node: NodeName::new("local").unwrap(),
            at: now,
            host: Some(Sample {
                at: now,
                values: [
                    (names::MEMORY_PERCENT.to_owned(), memory_percent),
                    (names::CPU_PERCENT.to_owned(), 10.0),
                ]
                .into(),
            }),
            services,
        }
    }

    /// Feeds `memory_percent` every second for `secs` seconds.
    async fn hold(&self, memory_percent: f64, secs: u64) {
        for _ in 0..secs {
            self.clock.advance(Duration::from_secs(1));
            self.shedder
                .on_metrics(&self.snapshot(memory_percent))
                .await;
        }
    }

    fn state(&self, name: &str) -> ContainerState {
        self.runtime
            .container(&format!("zefir-shop--{name}-1"))
            .unwrap()
            .state
    }

    fn route(&self, name: &str) -> RouteTarget {
        self.proxy
            .route(&format!("zefir-svc-shop--{name}"))
            .unwrap()
            .target
    }

    fn shed_names(&self) -> Vec<String> {
        self.shedder
            .status()
            .state
            .shed
            .iter()
            .map(|e| e.service.name.to_string())
            .collect()
    }

    /// Container starts and stops in order (`"stop <name>"`, `"start <name>"`).
    fn lifecycle(&self) -> Vec<String> {
        self.ops
            .lock()
            .unwrap()
            .iter()
            .filter(|op| op.starts_with("stop ") || op.starts_with("start "))
            .map(|op| {
                let mut parts = op.split_whitespace();
                let verb = parts.next().unwrap();
                let name = parts.next().unwrap();
                let short = name
                    .trim_start_matches("zefir-shop--")
                    .trim_end_matches("-1");
                format!("{verb} {short}")
            })
            .collect()
    }
}

#[tokio::test]
async fn sheds_tier_3_largest_first_routes_503_and_spares_tier_1() {
    let h = harness().await;
    h.deployed("db", Tier::Critical, 9e9).await;
    h.deployed("api", Tier::Normal, 5e8).await;
    h.deployed("small", Tier::Expendable, 1e6).await;
    h.deployed("big", Tier::Expendable, 8e8).await;

    h.hold(90.0, 9).await;
    assert!(h.lifecycle().is_empty(), "the trigger must be sustained");
    h.hold(90.0, 2).await;

    assert_eq!(h.lifecycle(), ["stop big", "stop small"]);
    assert_eq!(h.state("big"), ContainerState::Exited);
    assert_eq!(h.route("big"), RouteTarget::Maintenance);
    assert_eq!(h.route("small"), RouteTarget::Maintenance);
    assert_eq!(h.state("db"), ContainerState::Running);
    assert!(matches!(h.route("api"), RouteTarget::Upstreams(_)));
    // The grace period of the service is used.
    assert!(
        h.ops
            .lock()
            .unwrap()
            .iter()
            .any(|op| op == "stop zefir-shop--big-1 grace=3s")
    );
    assert_eq!(h.shedder.status().state.phase, ShedPhase::SheddingT3);
    assert_eq!(
        h.link.shedding(),
        [(true, vec!["big".to_owned(), "small".to_owned()])]
    );
}

#[tokio::test]
async fn escalates_then_restores_tier_2_before_tier_3_one_at_a_time() {
    let h = harness().await;
    h.deployed("db", Tier::Critical, 9e9).await;
    h.deployed("api", Tier::Normal, 5e8).await;
    h.deployed("batch", Tier::Expendable, 1e8).await;

    h.hold(97.0, 11).await;
    assert_eq!(h.lifecycle(), ["stop batch"]);
    // Escalation waits for the cooldown (30 s).
    h.hold(97.0, 29).await;
    assert_eq!(h.lifecycle(), ["stop batch"]);
    h.hold(97.0, 2).await;
    assert_eq!(h.lifecycle(), ["stop batch", "stop api"]);
    assert_eq!(h.shedder.status().state.phase, ShedPhase::SheddingT2);
    assert_eq!(h.state("db"), ContainerState::Running);

    // Calm for 20 s and the cooldown since the escalation (30 s), then one
    // restore every 5 s: tier 2 first.
    h.hold(40.0, 28).await;
    assert_eq!(h.lifecycle().len(), 2);
    h.hold(40.0, 1).await;
    assert_eq!(h.lifecycle(), ["stop batch", "stop api", "start api"]);
    assert!(matches!(h.route("api"), RouteTarget::Upstreams(_)));
    assert_eq!(h.route("batch"), RouteTarget::Maintenance);
    h.hold(40.0, 4).await;
    assert_eq!(h.lifecycle().len(), 3, "restores are staggered");
    h.hold(40.0, 1).await;
    assert_eq!(
        h.lifecycle(),
        ["stop batch", "stop api", "start api", "start batch"]
    );
    assert!(matches!(h.route("batch"), RouteTarget::Upstreams(_)));
    assert_eq!(h.shedder.status().state.phase, ShedPhase::Recovering);
    // Normal once the cooldown since recovery began has elapsed.
    h.hold(40.0, 30).await;
    let status = h.shedder.status();
    assert_eq!(status.state.phase, ShedPhase::Normal);
    assert_eq!(
        h.link.shedding(),
        [
            (true, vec!["batch".to_owned()]),
            (true, vec!["batch".to_owned(), "api".to_owned()]),
            (false, vec!["api".to_owned(), "batch".to_owned()]),
        ]
    );
}

#[tokio::test]
async fn state_survives_a_restart_without_restarting_anything() {
    let h = harness().await;
    h.deployed("api", Tier::Normal, 5e8).await;
    h.deployed("batch", Tier::Expendable, 1e8).await;
    h.hold(90.0, 11).await;
    assert_eq!(h.shed_names(), ["batch"]);

    // Something (a reboot, an operator with docker) brought the container back
    // and reset the route.
    h.runtime
        .state
        .lock()
        .unwrap()
        .containers
        .get_mut("zefir-shop--batch-1")
        .unwrap()
        .state = ContainerState::Running;
    let mut def = h.workloads.0.lock().unwrap()[1].clone();
    def.service.shed = false;
    h.manager.sync_route(&def).await.unwrap();
    h.ops.lock().unwrap().clear();

    let restarted = shedder_on(&h).await;
    assert_eq!(restarted.status().state, h.shedder.status().state);
    assert!(restarted.is_shed(def.service.id));
    restarted.resume().await;
    assert_eq!(h.lifecycle(), ["stop batch"]);
    assert_eq!(h.route("batch"), RouteTarget::Maintenance);
    assert_eq!(h.state("api"), ContainerState::Running);

    // Calm right after the restart: recovery needs a full sustain again.
    restarted.on_metrics(&h.snapshot(10.0)).await;
    assert_eq!(h.lifecycle(), ["stop batch"]);
}

#[tokio::test]
async fn shed_services_are_hidden_from_the_monitor() {
    let h = harness().await;
    let api = h.deployed("api", Tier::Normal, 5e8).await;
    let batch = h.deployed("batch", Tier::Expendable, 1e8).await;
    h.hold(90.0, 11).await;

    let overlay = h.shedder.workloads(h.workloads.clone());
    let defs = overlay.services().await.unwrap();
    let shed: Vec<bool> = defs.iter().map(|d| d.service.shed).collect();
    assert_eq!(shed, [false, true]);

    // The health monitor (with auto-restart) never probes nor restarts the shed
    // service, and samples only running ones.
    let prober = Arc::new(FakeProber::new(h.runtime.clone()));
    let mut options = MonitorOptions::new(NodeName::new("local").unwrap());
    options.auto_restart = true;
    let monitor = Monitor::new(
        h.manager.clone(),
        MonitorPorts {
            metrics: Arc::new(StaticHost(h.clock.clone())),
            prober: prober.clone(),
            rollups: Arc::new(SqliteMetricRollupRepository::new(h.pool.clone())),
            clock: h.clock.clone(),
            workloads: overlay,
            link: h.link.clone(),
        },
        options,
    );
    h.ops.lock().unwrap().clear();
    for _ in 0..10 {
        monitor.check_health().await;
        h.clock.advance(Duration::from_secs(5));
    }
    let monitored: Vec<ServiceId> = monitor.health().iter().map(|s| s.service.id).collect();
    assert_eq!(monitored, [api.service.id]);
    assert_eq!(h.lifecycle(), Vec::<String>::new());
    monitor.collect_metrics().await;
    let sample = monitor.samples().borrow().clone().unwrap();
    let sampled: Vec<ServiceId> = sample.services.iter().map(|(s, _)| s.id).collect();
    assert_eq!(sampled, [api.service.id]);
    assert_ne!(sampled, [batch.service.id]);
}

struct StaticHost(Arc<ManualClock>);

#[async_trait]
impl MetricsSource for StaticHost {
    async fn host_metrics(&self) -> Result<HostMetrics, MetricsError> {
        Ok(HostMetrics {
            at: self.0.now(),
            cpu_percent: 10.0,
            memory_total_bytes: 100,
            memory_used_bytes: 92,
            load_average: [0.0; 3],
            disks: vec![],
            network_rx_bytes: 0,
            network_tx_bytes: 0,
            network_rx_bytes_per_sec: 0.0,
            network_tx_bytes_per_sec: 0.0,
            details: zefir_domain::ports::HostDetails::default(),
        })
    }
}

#[tokio::test]
async fn the_loop_consumes_the_monitor_samples() {
    let h = harness().await;
    h.deployed("batch", Tier::Expendable, 1e8).await;
    let monitor = Arc::new(Monitor::new(
        h.manager.clone(),
        MonitorPorts {
            metrics: Arc::new(StaticHost(h.clock.clone())),
            prober: Arc::new(FakeProber::new(h.runtime.clone())),
            rollups: Arc::new(SqliteMetricRollupRepository::new(h.pool.clone())),
            clock: h.clock.clone(),
            workloads: h.shedder.workloads(h.workloads.clone()),
            link: h.link.clone(),
        },
        MonitorOptions::new(NodeName::new("local").unwrap()),
    ));
    let cancel = CancellationToken::new();
    let mut tasks = JoinSet::new();
    tasks.spawn(Arc::clone(&h.shedder).run(monitor.samples(), cancel.clone()));
    // 92 % memory for 12 s of samples.
    for _ in 0..13 {
        monitor.collect_metrics().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        h.clock.advance(Duration::from_secs(1));
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while h.shed_names().is_empty() {
        assert!(tokio::time::Instant::now() < deadline, "nothing was shed");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(h.shed_names(), ["batch"]);
    cancel.cancel();
    while tasks.join_next().await.is_some() {}
}

#[tokio::test]
async fn busy_and_stopped_services_are_not_shed() {
    let h = harness().await;
    let deploying = h.deployed("deploying", Tier::Expendable, 1e9).await;
    let stopped = h.deployed("stopped", Tier::Expendable, 1e9).await;
    h.workloads.0.lock().unwrap()[1].service.desired_state = DesiredState::Stopped;
    h.deployed("batch", Tier::Expendable, 1e6).await;
    let _guard = h.manager.begin_deploy(&deploying);
    let backing_up = h.deployed("backing-up", Tier::Expendable, 1e9).await;
    let _job = h.manager.try_begin_job(backing_up.service.id).unwrap();
    h.hold(90.0, 11).await;
    assert_eq!(h.lifecycle(), ["stop batch"]);
    assert!(!h.shedder.is_shed(stopped.service.id));
}

#[tokio::test]
async fn an_operator_start_releases_and_pins_until_normal() {
    let h = harness().await;
    let batch = h.deployed("batch", Tier::Expendable, 1e8).await;
    h.hold(90.0, 11).await;
    assert!(h.shedder.is_shed(batch.service.id));

    assert!(h.shedder.release(batch.service.id).await);
    assert!(!h.shedder.release(batch.service.id).await);
    let status = h.shedder.status();
    assert_eq!(status.state.pinned, [batch.service.id]);
    assert_eq!(
        status.state.last_action.unwrap().kind,
        ShedActionKind::Release
    );
    let mut def = batch.clone();
    h.shedder.overlay(&mut def);
    assert!(!def.service.shed);
    h.manager.start_service(&def).await.unwrap();

    // Pressure persists, but the pinned service is left alone.
    h.ops.lock().unwrap().clear();
    h.hold(97.0, 120).await;
    assert_eq!(h.lifecycle(), Vec::<String>::new());
}

#[tokio::test]
async fn release_all_restores_everything_and_ends_the_cycle() {
    let h = harness().await;
    h.deployed("api", Tier::Normal, 5e8).await;
    h.deployed("batch", Tier::Expendable, 1e8).await;
    h.hold(97.0, 45).await;
    assert_eq!(h.shed_names(), ["batch", "api"]);
    h.ops.lock().unwrap().clear();

    let status = h.shedder.release_all().await.unwrap();
    assert_eq!(status.state.phase, ShedPhase::Normal);
    assert_eq!(status.state.shed, []);
    assert_eq!(h.lifecycle(), ["start api", "start batch"]);
    assert_eq!(
        h.link.shedding().last().unwrap(),
        &(false, vec!["api".to_owned(), "batch".to_owned()])
    );
}

#[tokio::test]
async fn failed_stops_are_not_shed_and_forgotten_services_are_not_restored() {
    let h = harness().await;
    let api = h.deployed("api", Tier::Expendable, 5e8).await;
    let gone = h.deployed("gone", Tier::Expendable, 1e8).await;
    // The live container of `api` disappeared: stopping it fails.
    h.runtime
        .state
        .lock()
        .unwrap()
        .containers
        .remove("zefir-shop--api-1");
    h.hold(90.0, 11).await;
    assert_eq!(h.shed_names(), ["gone"]);
    assert!(!h.shedder.is_shed(api.service.id));
    assert_eq!(h.link.shedding(), [(true, vec!["gone".to_owned()])]);

    h.shedder.forget(gone.service.id).await;
    assert_eq!(h.shed_names(), Vec::<String>::new());
}

#[tokio::test]
async fn policy_overrides_persist_and_can_be_reset() {
    let h = harness().await;
    assert_eq!(h.shedder.status().source, PolicySource::Config);
    let mut bad = policy();
    bad.recovery.memory_percent = 99.0;
    assert!(matches!(
        h.shedder.set_policy(bad).await,
        Err(AgentError::Invalid(_))
    ));

    let mut custom = policy();
    custom.enabled = false;
    let status = h.shedder.set_policy(custom).await.unwrap();
    assert_eq!((status.policy, status.source), (custom, PolicySource::Api));
    let store = SqliteShedStateRepository::new(h.pool.clone());
    assert_eq!(store.load_policy().await.unwrap(), Some(custom));
    assert_eq!(shedder_on(&h).await.status().policy, custom);

    // Disabled: nothing happens under pressure.
    h.deployed("batch", Tier::Expendable, 1e8).await;
    h.hold(99.0, 60).await;
    assert_eq!(h.lifecycle(), Vec::<String>::new());

    let status = h.shedder.reset_policy().await.unwrap();
    assert_eq!(
        (status.policy, status.source),
        (policy(), PolicySource::Config)
    );
    assert_eq!(store.load_policy().await.unwrap(), None);

    let paused = h.shedder.set_paused(true).await;
    assert!(paused.state.paused);
    h.hold(99.0, 60).await;
    assert_eq!(h.lifecycle(), Vec::<String>::new());
    assert!(shedder_on(&h).await.status().state.paused);
}
