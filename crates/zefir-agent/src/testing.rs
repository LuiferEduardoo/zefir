//! In-memory test doubles for the agent's runtime-facing ports, sharing one
//! operation log so tests can assert the order of side effects across Docker and
//! Caddy, plus recording doubles of the Control Plane-facing ports
//! ([`FakeLink`], [`FakeWorkloads`]).
//!
//! Compiled for this crate's tests and, behind the `test-support` feature, for
//! dependents. Lock poisoning panics: these doubles only run inside tests.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::missing_panics_doc,
    clippy::must_use_candidate
)]

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt as _;
use zefir_domain::monitor::MonitorEvent;
use zefir_domain::ports::{
    BoxStream, ContainerEvent, ContainerId, ContainerInfo, ContainerRuntime, ContainerSpec,
    ContainerState, ContainerStats, ImagePruneFilter, Labels, LogLine, LogOptions, NetworkSpec,
    ObservedRoute, ProbeOutcome, ProbeTarget, Prober, ProxyError, ProxyGateway, ProxyRoute,
    PruneReport, RouteId, RouteTarget, RuntimeError, Upstream,
};
use zefir_domain::{ImageRef, RegistryAuth};
use zefir_domain::{NodeName, ProbeSpec, ValidationError};

use crate::monitor::{ControlLink, Heartbeat, MetricsSnapshot, WorkloadSource};
use crate::{AgentError, ServiceDefinition};

/// A shared, ordered log of side effects (`"create <name>"`, `"switch <upstream>"`).
pub type OpLog = Arc<Mutex<Vec<String>>>;

fn log(ops: &OpLog, entry: String) {
    ops.lock().unwrap().push(entry);
}

/// A container known to [`FakeRuntime`].
#[derive(Debug, Clone)]
pub struct FakeContainer {
    /// What the container was created from.
    pub spec: ContainerSpec,
    /// Its current state.
    pub state: ContainerState,
    /// Its address on the service network.
    pub address: IpAddr,
    /// The exit code once it exited.
    pub exit_code: Option<i64>,
}

/// Behavior knobs and observable state of [`FakeRuntime`].
#[derive(Debug, Default)]
pub struct RuntimeState {
    /// Containers by name.
    pub containers: BTreeMap<String, FakeContainer>,
    /// Images present locally.
    pub images: BTreeSet<String>,
    /// Digest of each local image.
    pub digests: BTreeMap<String, String>,
    /// Networks created so far.
    pub networks: Vec<NetworkSpec>,
    /// Exit code of migration containers (containers with a command).
    pub migration_exit: i64,
    /// Images whose containers exit right after starting.
    pub crashing_images: BTreeSet<String>,
    /// Images that fail to pull.
    pub unpullable: BTreeSet<String>,
    /// Output of each container, returned by `logs` (honoring `tail`).
    pub logs: BTreeMap<String, Vec<LogLine>>,
    /// Output of containers without an entry in `logs`, by role label value
    /// (`service`, `migration`): container names are random per deployment.
    pub role_logs: BTreeMap<String, Vec<LogLine>>,
    /// Private images: pulling one fails ("unauthorized") unless this exact
    /// credential is passed.
    pub private_images: BTreeMap<String, RegistryAuth>,
    /// The credential passed to every pull, in order.
    pub pull_auths: Vec<Option<RegistryAuth>>,
    next_ip: u8,
}

/// An in-memory [`ContainerRuntime`].
#[derive(Debug, Default)]
pub struct FakeRuntime {
    /// Behavior knobs and observable state.
    pub state: Mutex<RuntimeState>,
    /// The shared side-effect log.
    pub ops: OpLog,
}

impl FakeRuntime {
    /// An empty runtime logging to `ops`.
    pub fn new(ops: OpLog) -> Self {
        Self {
            state: Mutex::default(),
            ops,
        }
    }

    /// Adds a container directly (as if created by an earlier deployment).
    pub fn insert(&self, spec: ContainerSpec, state: ContainerState) {
        let mut st = self.state.lock().unwrap();
        st.next_ip += 1;
        let address = IpAddr::from([10, 0, 0, st.next_ip]);
        st.containers.insert(
            spec.name.clone(),
            FakeContainer {
                spec,
                state,
                address,
                exit_code: None,
            },
        );
    }

    /// The container named `name`, if any.
    pub fn container(&self, name: &str) -> Option<FakeContainer> {
        self.state.lock().unwrap().containers.get(name).cloned()
    }

    /// The names of every container.
    pub fn names(&self) -> Vec<String> {
        self.state
            .lock()
            .unwrap()
            .containers
            .keys()
            .cloned()
            .collect()
    }

    fn info(name: &str, c: &FakeContainer) -> ContainerInfo {
        let addresses = if c.state == ContainerState::Running {
            c.spec
                .networks
                .iter()
                .map(|n| (n.network.clone(), c.address))
                .collect()
        } else {
            BTreeMap::new()
        };
        ContainerInfo {
            id: ContainerId(format!("id-{name}")),
            name: name.to_owned(),
            image: c.spec.image.to_string(),
            state: c.state,
            labels: c.spec.labels.clone(),
            networks: c.spec.networks.iter().map(|n| n.network.clone()).collect(),
            addresses,
            exit_code: c.exit_code,
            restart_count: 0,
        }
    }

    fn missing(name: &str) -> RuntimeError {
        RuntimeError::NotFound(format!("container `{name}`"))
    }
}

#[async_trait]
impl ContainerRuntime for FakeRuntime {
    async fn ensure_network(&self, spec: &NetworkSpec) -> Result<(), RuntimeError> {
        let mut st = self.state.lock().unwrap();
        if !st.networks.iter().any(|n| n.name == spec.name) {
            st.networks.push(spec.clone());
        }
        Ok(())
    }

    async fn remove_network(&self, name: &str) -> Result<(), RuntimeError> {
        let mut st = self.state.lock().unwrap();
        if st
            .containers
            .values()
            .any(|c| c.spec.networks.iter().any(|n| n.network == name))
        {
            return Err(RuntimeError::Conflict(format!(
                "network `{name}` has active endpoints"
            )));
        }
        let before = st.networks.len();
        st.networks.retain(|n| n.name != name);
        if st.networks.len() != before {
            log(&self.ops, format!("remove-network {name}"));
        }
        Ok(())
    }

    async fn image_exists(&self, image: &ImageRef) -> Result<bool, RuntimeError> {
        Ok(self.state.lock().unwrap().images.contains(image.as_str()))
    }

    async fn pull_image<'a>(
        &self,
        image: &ImageRef,
        auth: Option<&'a RegistryAuth>,
    ) -> Result<(), RuntimeError> {
        log(&self.ops, format!("pull {image}"));
        let mut st = self.state.lock().unwrap();
        st.pull_auths.push(auth.cloned());
        if let Some(required) = st.private_images.get(image.as_str())
            && auth != Some(required)
        {
            return Err(RuntimeError::Other(format!(
                "error from registry: unauthorized (pulling `{image}`)"
            )));
        }
        if st.unpullable.contains(image.as_str()) {
            return Err(RuntimeError::NotFound(format!("image `{image}`")));
        }
        st.images.insert(image.to_string());
        Ok(())
    }

    async fn create_container(&self, spec: &ContainerSpec) -> Result<ContainerId, RuntimeError> {
        spec.validate()?;
        if self.container(&spec.name).is_some() {
            return Err(RuntimeError::Conflict(spec.name.clone()));
        }
        log(&self.ops, format!("create {}", spec.name));
        self.insert(spec.clone(), ContainerState::Created);
        Ok(ContainerId(format!("id-{}", spec.name)))
    }

    async fn start_container(&self, name: &str) -> Result<(), RuntimeError> {
        log(&self.ops, format!("start {name}"));
        let mut st = self.state.lock().unwrap();
        let migration_exit = st.migration_exit;
        let crashing = st.crashing_images.clone();
        let c = st
            .containers
            .get_mut(name)
            .ok_or_else(|| Self::missing(name))?;
        let migration = match c.spec.labels.get(zefir_domain::naming::labels::ROLE) {
            Some(role) => role == zefir_domain::naming::labels::ROLE_MIGRATION,
            None => c.spec.cmd.is_some(),
        };
        if migration {
            // Migration containers run to completion immediately.
            c.state = ContainerState::Exited;
            c.exit_code = Some(migration_exit);
        } else if crashing.contains(c.spec.image.as_str()) {
            c.state = ContainerState::Exited;
            c.exit_code = Some(1);
        } else {
            c.state = ContainerState::Running;
        }
        Ok(())
    }

    async fn stop_container(&self, name: &str, grace: Duration) -> Result<(), RuntimeError> {
        log(&self.ops, format!("stop {name} grace={}s", grace.as_secs()));
        let mut st = self.state.lock().unwrap();
        let c = st
            .containers
            .get_mut(name)
            .ok_or_else(|| Self::missing(name))?;
        c.state = ContainerState::Exited;
        c.exit_code = Some(0);
        Ok(())
    }

    async fn remove_container(&self, name: &str, _force: bool) -> Result<(), RuntimeError> {
        if self.state.lock().unwrap().containers.remove(name).is_some() {
            log(&self.ops, format!("remove {name}"));
        }
        Ok(())
    }

    async fn inspect_container(&self, name: &str) -> Result<Option<ContainerInfo>, RuntimeError> {
        Ok(self.container(name).map(|c| Self::info(name, &c)))
    }

    async fn list_containers(&self, labels: &Labels) -> Result<Vec<ContainerInfo>, RuntimeError> {
        let st = self.state.lock().unwrap();
        Ok(st
            .containers
            .iter()
            .filter(|(_, c)| labels.iter().all(|(k, v)| c.spec.labels.get(k) == Some(v)))
            .map(|(name, c)| Self::info(name, c))
            .collect())
    }

    fn logs(
        &self,
        name: &str,
        options: LogOptions,
    ) -> BoxStream<'static, Result<LogLine, RuntimeError>> {
        let st = self.state.lock().unwrap();
        let Some(container) = st.containers.get(name) else {
            return futures_util::stream::iter([Err(Self::missing(name))]).boxed();
        };
        let mut lines = st
            .logs
            .get(name)
            .or_else(|| {
                container
                    .spec
                    .labels
                    .get(zefir_domain::naming::labels::ROLE)
                    .and_then(|role| st.role_logs.get(role))
            })
            .cloned()
            .unwrap_or_default();
        if let Some(tail) = options.tail {
            let skip = lines.len().saturating_sub(tail as usize);
            lines.drain(..skip);
        }
        futures_util::stream::iter(lines.into_iter().map(Ok)).boxed()
    }

    async fn stats(&self, name: &str) -> Result<ContainerStats, RuntimeError> {
        match self.container(name) {
            Some(c) if c.state == ContainerState::Running => Ok(ContainerStats {
                cpu_percent: 12.5,
                memory_usage_bytes: 1_000,
                memory_limit_bytes: 4_000,
                ..ContainerStats::default()
            }),
            Some(_) => Err(RuntimeError::Conflict(format!(
                "container `{name}` is not running"
            ))),
            None => Err(Self::missing(name)),
        }
    }

    fn events(&self) -> BoxStream<'static, Result<ContainerEvent, RuntimeError>> {
        futures_util::stream::empty().boxed()
    }

    async fn prune_images(&self, filter: &ImagePruneFilter) -> Result<PruneReport, RuntimeError> {
        log(
            &self.ops,
            format!(
                "prune labels={:?} dangling={}",
                filter.labels(),
                filter.dangling_only()
            ),
        );
        Ok(PruneReport::default())
    }

    async fn wait_container(&self, name: &str) -> Result<i64, RuntimeError> {
        log(&self.ops, format!("wait {name}"));
        self.container(name)
            .and_then(|c| c.exit_code)
            .ok_or_else(|| Self::missing(name))
    }

    async fn image_digest(&self, image: &ImageRef) -> Result<Option<ImageRef>, RuntimeError> {
        let st = self.state.lock().unwrap();
        Ok(st
            .digests
            .get(image.as_str())
            .map(|d| ImageRef::new(d.as_str()).unwrap()))
    }

    async fn remove_image(&self, image: &ImageRef) -> Result<bool, RuntimeError> {
        let mut st = self.state.lock().unwrap();
        let in_use = st
            .containers
            .values()
            .any(|c| c.spec.image.as_str() == image.as_str());
        if in_use {
            return Err(RuntimeError::Conflict(format!("image `{image}` in use")));
        }
        let removed = st.images.remove(image.as_str());
        drop(st);
        if removed {
            log(&self.ops, format!("remove-image {image}"));
        }
        Ok(removed)
    }
}

/// An in-memory [`ProxyGateway`].
#[derive(Debug, Default)]
pub struct FakeProxy {
    /// Published routes.
    pub routes: Mutex<BTreeMap<RouteId, ProxyRoute>>,
    /// Makes `switch_upstreams` fail as if Caddy were down.
    pub fail_switch: Mutex<bool>,
    /// Makes `list_routes` fail as if Caddy were down.
    pub fail_list: Mutex<bool>,
    /// The shared side-effect log.
    pub ops: OpLog,
}

impl FakeProxy {
    /// An empty gateway logging to `ops`.
    pub fn new(ops: OpLog) -> Self {
        Self {
            ops,
            ..Self::default()
        }
    }

    /// The route `id`, if published.
    pub fn route(&self, id: &str) -> Option<ProxyRoute> {
        self.routes
            .lock()
            .unwrap()
            .get(&RouteId::new(id).unwrap())
            .cloned()
    }
}

fn describe(target: &RouteTarget) -> String {
    match target {
        RouteTarget::Maintenance => "maintenance".to_owned(),
        RouteTarget::Upstreams(u) => u.iter().map(Upstream::dial).collect::<Vec<_>>().join(","),
    }
}

#[async_trait]
impl ProxyGateway for FakeProxy {
    async fn bootstrap(&self) -> Result<(), ProxyError> {
        Ok(())
    }

    async fn upsert_route(&self, route: &ProxyRoute) -> Result<(), ProxyError> {
        route.validate()?;
        log(&self.ops, format!("route {}", describe(&route.target)));
        self.routes
            .lock()
            .unwrap()
            .insert(route.id.clone(), route.clone());
        Ok(())
    }

    async fn remove_route(&self, id: &RouteId) -> Result<(), ProxyError> {
        if self.routes.lock().unwrap().remove(id).is_some() {
            log(&self.ops, format!("unroute {id}"));
        }
        Ok(())
    }

    async fn switch_upstreams(
        &self,
        id: &RouteId,
        upstreams: &[Upstream],
    ) -> Result<(), ProxyError> {
        if *self.fail_switch.lock().unwrap() {
            return Err(ProxyError::Unavailable("caddy is down".into()));
        }
        let mut routes = self.routes.lock().unwrap();
        let route = routes
            .get_mut(id)
            .ok_or_else(|| ProxyError::RouteNotFound(id.clone()))?;
        if route.target == RouteTarget::Maintenance {
            return Err(ProxyError::Rejected {
                status: 409,
                message: "maintenance".into(),
            });
        }
        if upstreams.is_empty() {
            return Err(ProxyError::Invalid(ValidationError::new(
                "upstreams",
                "",
                "empty",
            )));
        }
        route.target = RouteTarget::Upstreams(upstreams.to_vec());
        log(
            &self.ops,
            format!(
                "switch {}",
                describe(&RouteTarget::Upstreams(upstreams.to_vec()))
            ),
        );
        Ok(())
    }

    async fn list_route_ids(&self) -> Result<Vec<RouteId>, ProxyError> {
        Ok(self.routes.lock().unwrap().keys().cloned().collect())
    }

    async fn list_routes(&self) -> Result<Vec<ObservedRoute>, ProxyError> {
        if *self.fail_list.lock().unwrap() {
            return Err(ProxyError::Unavailable("caddy is down".into()));
        }
        Ok(self
            .routes
            .lock()
            .unwrap()
            .values()
            .map(|route| ObservedRoute {
                id: route.id.clone(),
                route: Some(route.clone()),
            })
            .collect())
    }
}

/// A [`Prober`] that asks the [`FakeRuntime`] which image answers on an address.
#[derive(Debug)]
pub struct FakeProber {
    /// The runtime whose containers answer probes.
    pub runtime: Arc<FakeRuntime>,
    /// Images that never pass a probe.
    pub unhealthy_images: Mutex<BTreeSet<String>>,
    /// Probes run so far.
    pub probes: Mutex<u32>,
}

impl FakeProber {
    /// A prober over `runtime`.
    pub fn new(runtime: Arc<FakeRuntime>) -> Self {
        Self {
            runtime,
            unhealthy_images: Mutex::default(),
            probes: Mutex::new(0),
        }
    }
}

#[async_trait]
impl Prober for FakeProber {
    async fn probe(&self, target: ProbeTarget, _spec: &ProbeSpec) -> ProbeOutcome {
        *self.probes.lock().unwrap() += 1;
        let st = self.runtime.state.lock().unwrap();
        let container = st
            .containers
            .values()
            .find(|c| c.address == target.address && c.state == ContainerState::Running);
        match container {
            Some(c)
                if !self
                    .unhealthy_images
                    .lock()
                    .unwrap()
                    .contains(c.spec.image.as_str()) =>
            {
                ProbeOutcome::Healthy
            }
            Some(_) => ProbeOutcome::Unhealthy("503 from /health".into()),
            None => ProbeOutcome::Unhealthy("connection refused".into()),
        }
    }
}

/// A [`ControlLink`] that records everything reported to it.
#[derive(Debug, Default)]
pub struct FakeLink {
    /// Heartbeats, in order.
    pub beats: Mutex<Vec<Heartbeat>>,
    /// Monitor events, in order.
    pub events: Mutex<Vec<MonitorEvent>>,
    /// Metric snapshots, in order.
    pub snapshots: Mutex<Vec<MetricsSnapshot>>,
}

impl FakeLink {
    /// Drains the recorded events.
    pub fn take_events(&self) -> Vec<MonitorEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }
}

#[async_trait]
impl ControlLink for FakeLink {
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

/// A [`WorkloadSource`] serving a mutable list of definitions.
#[derive(Debug, Default)]
pub struct FakeWorkloads(pub Mutex<Vec<ServiceDefinition>>);

#[async_trait]
impl WorkloadSource for FakeWorkloads {
    async fn services(&self) -> Result<Vec<ServiceDefinition>, AgentError> {
        Ok(self.0.lock().unwrap().clone())
    }
}
