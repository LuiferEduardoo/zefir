//! Monitoring: the agent's background loops (milestone M3).
//!
//! A [`Monitor`] owns the runtime view of its node and runs these loops (see
//! [`Monitor::spawn`]):
//!
//! | Loop | Every | Does |
//! |---|---|---|
//! | metrics | `sample_interval` (5 s) | host metrics + container stats → ring buffer, 1-minute rollups, disk alarms, live snapshot |
//! | health | `health_tick` (1 s) | probes each due service per its [`ProbeSpec`], tracks health, optional auto-restart; crash-loop recovery |
//! | crash loop | Docker events | counts unexpected container exits per service |
//! | heartbeat | `heartbeat_interval` (5 s) | tells the Control Plane this agent is alive |
//! | cleanup | `cleanup_interval` (1 h) | deletes rollups older than the retention |
//!
//! The agent reports upward only through [`ControlLink`] (in-process in all-in-one
//! mode, gRPC in M6) and learns which services it runs from a [`WorkloadSource`].
//! Every metrics sample is also published locally ([`Monitor::samples`]) for the
//! [`crate::shedding::Shedder`], so host metrics are read once per interval.
//! [`ExternalHeartbeat`] pings a dead man's switch.

mod crash;
mod health;
mod heartbeat;
mod metrics;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::warn;
use zefir_domain::monitor::{
    Backoff, CrashLoopDetector, CrashLoopPolicy, HealthState, HealthTracker, LevelAlarm,
    MetricSubject, MonitorEvent, RollupAccumulator, Sample, SampleRing, ServiceRef,
};
use zefir_domain::ports::{Clock, MetricRollupRepository, MetricsSource, Prober};
use zefir_domain::{NodeName, ProbeSpec, ServiceId, Timestamp};

pub use heartbeat::ExternalHeartbeat;
pub(crate) use heartbeat::random_up_to;

use crate::{AgentError, ServiceDefinition, ServiceManager};

/// A heartbeat from an agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Heartbeat {
    /// The agent's node.
    pub node: NodeName,
    /// When it was sent.
    pub at: Timestamp,
}

/// The latest metrics of a node, pushed to live clients.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricsSnapshot {
    /// The node.
    pub node: NodeName,
    /// When it was taken.
    pub at: Timestamp,
    /// Host metrics, if they could be read.
    pub host: Option<Sample>,
    /// Metrics of each running service.
    pub services: Vec<(ServiceRef, Sample)>,
}

/// What an agent sends to the Control Plane. Delivery is the link's concern
/// (in-process it cannot fail; remote links buffer while disconnected).
#[async_trait]
pub trait ControlLink: Send + Sync {
    /// The agent is alive.
    async fn heartbeat(&self, beat: Heartbeat);
    /// Something happened on the node.
    async fn event(&self, node: &NodeName, event: MonitorEvent);
    /// Fresh metrics.
    async fn metrics(&self, snapshot: MetricsSnapshot);
}

/// The services this node should run (with their probes and secrets).
#[async_trait]
pub trait WorkloadSource: Send + Sync {
    /// Every service assigned to this node.
    async fn services(&self) -> Result<Vec<ServiceDefinition>, AgentError>;
}

/// Tunables of the monitoring loops.
#[derive(Debug, Clone, PartialEq)]
pub struct MonitorOptions {
    /// This node's name.
    pub node: NodeName,
    /// Time between metric samples.
    pub sample_interval: Duration,
    /// How much raw history the in-memory ring buffer keeps.
    pub ring_retention: Duration,
    /// How long 1-minute rollups are kept.
    pub rollup_retention: Duration,
    /// Time between rollup cleanups.
    pub cleanup_interval: Duration,
    /// Mount points whose usage raises disk alerts.
    pub disk_threshold_percent: f64,
    /// Usage at which a disk alert resolves (hysteresis).
    pub disk_clear_percent: f64,
    /// Granularity of the health scheduler (each service runs at its own probe
    /// interval).
    pub health_tick: Duration,
    /// Restart services that become unhealthy.
    pub auto_restart: bool,
    /// First wait between automatic restarts of the same service.
    pub restart_backoff: Duration,
    /// Maximum wait between automatic restarts.
    pub restart_backoff_max: Duration,
    /// Crash-loop detection.
    pub crash_loop: CrashLoopPolicy,
    /// Exits within this delay after a `kill`/`stop` are expected, not crashes.
    pub expected_exit_grace: Duration,
    /// Time between heartbeats to the Control Plane.
    pub heartbeat_interval: Duration,
}

impl MonitorOptions {
    /// Defaults for a node.
    #[must_use]
    pub fn new(node: NodeName) -> Self {
        Self {
            node,
            sample_interval: Duration::from_secs(5),
            ring_retention: Duration::from_secs(3_600),
            rollup_retention: Duration::from_hours(7 * 24),
            cleanup_interval: Duration::from_hours(1),
            disk_threshold_percent: 85.0,
            disk_clear_percent: 80.0,
            health_tick: Duration::from_secs(1),
            auto_restart: false,
            restart_backoff: Duration::from_secs(30),
            restart_backoff_max: Duration::from_secs(600),
            crash_loop: CrashLoopPolicy::default(),
            expected_exit_grace: Duration::from_secs(30),
            heartbeat_interval: Duration::from_secs(5),
        }
    }
}

/// The ports the monitor needs besides the [`ServiceManager`].
#[derive(Clone)]
pub struct MonitorPorts {
    /// Host metrics.
    pub metrics: Arc<dyn MetricsSource>,
    /// Health probes.
    pub prober: Arc<dyn Prober>,
    /// Persisted rollups.
    pub rollups: Arc<dyn MetricRollupRepository>,
    /// Time.
    pub clock: Arc<dyn Clock>,
    /// Which services run here.
    pub workloads: Arc<dyn WorkloadSource>,
    /// Where to report.
    pub link: Arc<dyn ControlLink>,
}

/// The health of one service, as reported by [`Monitor::health`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceHealth {
    /// The service.
    pub service: ServiceRef,
    /// Current state.
    pub state: HealthState,
    /// When the state began.
    pub since: Timestamp,
    /// Last probe.
    pub last_checked: Option<Timestamp>,
    /// Last probe failure.
    pub last_error: Option<String>,
    /// Consecutive failed probes.
    pub consecutive_failures: u32,
    /// Automatic restarts since it was last healthy.
    pub restarts: u32,
    /// `true` while the container is in a crash loop.
    pub crash_looping: bool,
}

struct HealthEntry {
    service: ServiceRef,
    container: String,
    spec: ProbeSpec,
    tracker: HealthTracker,
    next_probe: Timestamp,
    backoff: Backoff,
}

struct CrashEntry {
    service: ServiceRef,
    detector: CrashLoopDetector,
}

struct State {
    host: SampleRing,
    services: HashMap<ServiceId, SampleRing>,
    rollups: RollupAccumulator,
    disks: BTreeMap<String, LevelAlarm>,
    health: HashMap<ServiceId, HealthEntry>,
    crashes: HashMap<ServiceId, CrashEntry>,
    /// Last `kill`/`stop` per container id: the exit that follows is expected.
    stops: HashMap<String, Timestamp>,
}

/// The agent's monitoring: metrics store, health monitor, crash-loop detector and
/// heartbeats. Cheap to share as `Arc<Monitor>`.
pub struct Monitor {
    manager: ServiceManager,
    ports: MonitorPorts,
    options: MonitorOptions,
    state: Mutex<State>,
    samples: watch::Sender<Option<Arc<MetricsSnapshot>>>,
}

impl std::fmt::Debug for Monitor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Monitor")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl Monitor {
    /// Wires a monitor.
    #[must_use]
    pub fn new(manager: ServiceManager, ports: MonitorPorts, options: MonitorOptions) -> Self {
        let capacity = SampleRing::capacity_for(options.ring_retention, options.sample_interval);
        Self {
            manager,
            ports,
            state: Mutex::new(State {
                host: SampleRing::new(capacity),
                services: HashMap::new(),
                rollups: RollupAccumulator::new(RollupAccumulator::MINUTE),
                disks: BTreeMap::new(),
                health: HashMap::new(),
                crashes: HashMap::new(),
                stops: HashMap::new(),
            }),
            options,
            samples: watch::Sender::new(None),
        }
    }

    /// The latest metrics sample (host and running services), updated every
    /// `sample_interval`. Local consumers such as the shedder subscribe here
    /// instead of reading host metrics again.
    #[must_use]
    pub fn samples(&self) -> watch::Receiver<Option<Arc<MetricsSnapshot>>> {
        self.samples.subscribe()
    }

    /// The options in use.
    #[must_use]
    pub fn options(&self) -> &MonitorOptions {
        &self.options
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn ring_capacity(&self) -> usize {
        SampleRing::capacity_for(self.options.ring_retention, self.options.sample_interval)
    }

    async fn emit(&self, events: Vec<MonitorEvent>) {
        for event in events {
            self.ports.link.event(&self.options.node, event).await;
        }
    }

    /// Starts every loop on `tasks`; they stop when `cancel` is cancelled (open
    /// rollup buckets are flushed on the way out).
    pub fn spawn(self: &Arc<Self>, tasks: &mut JoinSet<()>, cancel: &CancellationToken) {
        let me = Arc::clone(self);
        let token = cancel.clone();
        tasks.spawn(async move {
            every(me.options.sample_interval, &token, || me.collect_metrics()).await;
            me.flush_rollups().await;
        });
        let me = Arc::clone(self);
        let token = cancel.clone();
        tasks.spawn(async move {
            every(me.options.health_tick, &token, || me.check_health()).await;
        });
        let me = Arc::clone(self);
        let token = cancel.clone();
        tasks.spawn(async move { me.watch_container_events(&token).await });
        let me = Arc::clone(self);
        let token = cancel.clone();
        tasks.spawn(async move {
            every(me.options.heartbeat_interval, &token, || me.heartbeat()).await;
        });
        let me = Arc::clone(self);
        let token = cancel.clone();
        tasks.spawn(async move {
            every(me.options.cleanup_interval, &token, || async {
                if let Err(err) = me.cleanup().await {
                    warn!(error = %err, "metric rollup cleanup failed");
                }
            })
            .await;
        });
    }

    /// Sends one heartbeat to the Control Plane.
    pub async fn heartbeat(&self) {
        self.ports
            .link
            .heartbeat(Heartbeat {
                node: self.options.node.clone(),
                at: self.ports.clock.now(),
            })
            .await;
    }

    /// Deletes rollups older than the retention; returns how many.
    ///
    /// # Errors
    ///
    /// The repository's error.
    pub async fn cleanup(&self) -> Result<u64, AgentError> {
        let now = self.ports.clock.now();
        let cutoff = Timestamp::from_millis(now.as_millis().saturating_sub(
            i64::try_from(self.options.rollup_retention.as_millis()).unwrap_or(i64::MAX),
        ));
        Ok(self.ports.rollups.delete_before(cutoff).await?)
    }
}

/// Runs `step` every `interval` (the first run is immediate) until `cancel`.
async fn every<F, Fut>(interval: Duration, cancel: &CancellationToken, mut step: F)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = ()>,
{
    let mut ticker = tokio::time::interval(interval.max(Duration::from_millis(10)));
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = cancel.cancelled() => return,
            _ = ticker.tick() => {}
        }
        tokio::select! {
            () = cancel.cancelled() => return,
            () = step() => {}
        }
    }
}

/// The subject key of a service.
fn subject(id: ServiceId) -> MetricSubject {
    MetricSubject::Service(id)
}

fn service_ref(def: &ServiceDefinition) -> ServiceRef {
    ServiceRef {
        id: def.service.id,
        project: def.project.name.clone(),
        name: def.service.name.clone(),
    }
}
