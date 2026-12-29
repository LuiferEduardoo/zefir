//! Priority Shedding on this node (milestone M4).
//!
//! The [`Shedder`] feeds every host metrics sample published by the
//! [`Monitor`](crate::monitor::Monitor) (no second poll of `/proc`) to the
//! domain's [`HysteresisController`] and executes the resulting plans through
//! the [`ServiceManager`]: a shed service's route switches to the `503`
//! maintenance handler and its container is stopped gracefully; a restored one
//! starts again and gets its upstream back.
//!
//! The agent owns the truth about what is shed: the controller state (phase,
//! shed services, pins, pause) and the API policy override live in `agent.db`
//! ([`ShedStateRepository`]), written **before** each action, so a restarted
//! agent resumes where it stopped: shed services stay stopped (and are stopped
//! again if something brought them back), nothing is restarted blindly.
//!
//! Coordination with the rest of the agent:
//!
//! - **Health monitor / auto-restart, metrics**: they read their services through
//!   [`Shedder::workloads`], which marks shed services `shed = true`, so
//!   [`ServiceDefinition::should_run`] is `false` and they are skipped.
//! - **Deploys**: a shed service cannot be deployed (the Control Plane answers
//!   `409`; the agent fails such a deployment without touching the node).
//! - **Manual start/restart** of a shed service: allowed. It leaves the shed list
//!   and is pinned (never stopped again by shedding) until the controller is back
//!   to Normal ([`Shedder::release`]). A manual stop or removal just forgets it
//!   ([`Shedder::forget`]).

#[cfg(test)]
mod tests;

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use async_trait::async_trait;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use zefir_domain::monitor::{MonitorEvent, ServiceRef, names};
use zefir_domain::ports::{Clock, ContainerState, ShedStateRepository};
use zefir_domain::shedding::{
    HysteresisController, Pressure, ShedCandidate, ShedPlan, ShedPolicy, ShedSnapshot,
};
use zefir_domain::{DesiredState, NodeName, ServiceId};

use crate::monitor::{ControlLink, MetricsSnapshot, WorkloadSource};
use crate::{AgentError, ServiceDefinition, ServiceManager};

/// Where the policy in use comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicySource {
    /// The configuration file / environment (the node default).
    Config,
    /// Set through the API; persisted in `agent.db` and kept across restarts.
    Api,
}

impl PolicySource {
    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Config => "config",
            Self::Api => "api",
        }
    }
}

/// The shedder's state, as reported by [`Shedder::status`].
#[derive(Debug, Clone, PartialEq)]
pub struct ShedStatus {
    /// The policy in use.
    pub policy: ShedPolicy,
    /// Where it comes from.
    pub source: PolicySource,
    /// The controller state.
    pub state: ShedSnapshot,
}

/// The ports a [`Shedder`] needs besides the [`ServiceManager`].
#[derive(Clone)]
pub struct ShedderPorts {
    /// The services of this node (unfiltered: the shedder marks shed ones).
    pub workloads: Arc<dyn WorkloadSource>,
    /// Where `Shedding` events go.
    pub link: Arc<dyn ControlLink>,
    /// Persisted state and policy override.
    pub store: Arc<dyn ShedStateRepository>,
    /// Time.
    pub clock: Arc<dyn Clock>,
}

struct Inner {
    controller: HysteresisController,
    source: PolicySource,
}

/// Runs Priority Shedding on this node. Cheap to share as `Arc<Shedder>`.
pub struct Shedder {
    manager: ServiceManager,
    ports: ShedderPorts,
    node: NodeName,
    config_policy: ShedPolicy,
    inner: Mutex<Inner>,
    /// Serializes plan execution with operator actions, so a stop and a manual
    /// start of the same service never interleave.
    ops: tokio::sync::Mutex<()>,
}

impl std::fmt::Debug for Shedder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Shedder")
            .field("node", &self.node)
            .finish_non_exhaustive()
    }
}

impl Shedder {
    /// Wires a shedder, resuming the persisted state and policy override (the
    /// `config_policy` applies when no override was set through the API).
    ///
    /// # Errors
    ///
    /// [`AgentError::Invalid`] for an invalid `config_policy`, or the store's
    /// error.
    pub async fn load(
        manager: ServiceManager,
        ports: ShedderPorts,
        node: NodeName,
        config_policy: ShedPolicy,
    ) -> Result<Self, AgentError> {
        config_policy.validate()?;
        let (policy, source) = match ports.store.load_policy().await? {
            Some(policy) => (policy, PolicySource::Api),
            None => (config_policy, PolicySource::Config),
        };
        let controller = match ports.store.load_state().await? {
            Some(state) => HysteresisController::resume(policy, state),
            None => HysteresisController::new(policy, ports.clock.now()),
        };
        Ok(Self {
            manager,
            ports,
            node,
            config_policy,
            inner: Mutex::new(Inner { controller, source }),
            ops: tokio::sync::Mutex::new(()),
        })
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `true` if `service` is shed on this node.
    #[must_use]
    pub fn is_shed(&self, service: ServiceId) -> bool {
        self.inner().controller.is_shed(service)
    }

    /// Marks `def` as shed if it is (`shed` comes from the agent, never from the
    /// Control Plane).
    pub fn overlay(&self, def: &mut ServiceDefinition) {
        def.service.shed = self.is_shed(def.service.id);
    }

    /// `inner` with shed services marked, for the monitor (health checks,
    /// auto-restart and metrics skip shed services).
    #[must_use]
    pub fn workloads(self: &Arc<Self>, inner: Arc<dyn WorkloadSource>) -> Arc<dyn WorkloadSource> {
        Arc::new(ShedAwareWorkloads {
            inner,
            shedder: Arc::clone(self),
        })
    }

    /// The policy, its source and the controller state.
    #[must_use]
    pub fn status(&self) -> ShedStatus {
        let inner = self.inner();
        ShedStatus {
            policy: *inner.controller.policy(),
            source: inner.source,
            state: inner.controller.snapshot().clone(),
        }
    }

    async fn persist(&self) {
        let state = self.inner().controller.snapshot().clone();
        if let Err(err) = self.ports.store.save_state(&state).await {
            warn!(error = %err, "cannot persist the shedding state");
        }
    }

    /// Replaces the policy (persisted as an override of the configuration).
    ///
    /// # Errors
    ///
    /// [`AgentError::Invalid`] for an incoherent policy, or the store's error.
    pub async fn set_policy(&self, policy: ShedPolicy) -> Result<ShedStatus, AgentError> {
        policy.validate()?;
        let _ops = self.ops.lock().await;
        self.ports.store.save_policy(Some(policy)).await?;
        {
            let mut inner = self.inner();
            inner.controller.set_policy(policy);
            inner.source = PolicySource::Api;
        }
        info!(enabled = policy.enabled, "shedding policy updated");
        Ok(self.status())
    }

    /// Drops the API override: the configuration's policy applies again.
    ///
    /// # Errors
    ///
    /// The store's error.
    pub async fn reset_policy(&self) -> Result<ShedStatus, AgentError> {
        let _ops = self.ops.lock().await;
        self.ports.store.save_policy(None).await?;
        {
            let mut inner = self.inner();
            inner.controller.set_policy(self.config_policy);
            inner.source = PolicySource::Config;
        }
        info!("shedding policy reset to the configuration");
        Ok(self.status())
    }

    /// Pauses (or resumes) automatic shedding. Shed services stay shed while
    /// paused; use [`Self::release_all`] to bring them back.
    pub async fn set_paused(&self, paused: bool) -> ShedStatus {
        let _ops = self.ops.lock().await;
        self.inner().controller.set_paused(paused);
        self.persist().await;
        info!(paused, "automatic shedding paused state changed");
        self.status()
    }

    /// Restores every shed service now (tier 2 first, then tier 3) and returns the
    /// controller to Normal.
    ///
    /// # Errors
    ///
    /// The workload source's error (nothing is changed then).
    pub async fn release_all(&self) -> Result<ShedStatus, AgentError> {
        let _ops = self.ops.lock().await;
        let defs = self.ports.workloads.services().await?;
        let now = self.ports.clock.now();
        let plan = self.inner().controller.release_all(now);
        info!(count = plan.restore.len(), "releasing every shed service");
        self.execute(plan, &defs).await;
        Ok(self.status())
    }

    /// An operator starts or restarts `service`: if it was shed it leaves the
    /// shed list and is pinned until the controller is back to Normal. Returns
    /// `true` if it was shed.
    pub async fn release(&self, service: ServiceId) -> bool {
        let _ops = self.ops.lock().await;
        let now = self.ports.clock.now();
        let released = self.inner().controller.release(service, now);
        if let Some(entry) = &released {
            info!(service = %entry.service, "shed service started by an operator; pinned until shedding ends");
            self.persist().await;
        }
        released.is_some()
    }

    /// An operator stopped or removed `service`: it no longer needs restoring.
    pub async fn forget(&self, service: ServiceId) {
        let _ops = self.ops.lock().await;
        let was_shed = {
            let mut inner = self.inner();
            let shed = inner.controller.is_shed(service);
            inner.controller.forget(service);
            shed
        };
        if was_shed {
            self.persist().await;
        }
    }

    /// Re-asserts the persisted state after a restart: every shed service gets its
    /// maintenance route back and is stopped again if something started it. No
    /// service is started.
    pub async fn resume(&self) {
        let _ops = self.ops.lock().await;
        let shed: Vec<ServiceId> = self
            .inner()
            .controller
            .snapshot()
            .shed
            .iter()
            .map(|e| e.service.id)
            .collect();
        if shed.is_empty() {
            return;
        }
        let defs = match self.ports.workloads.services().await {
            Ok(defs) => defs,
            Err(err) => {
                warn!(error = %err, "cannot list services to resume shedding");
                return;
            }
        };
        info!(count = shed.len(), "resuming shedding state");
        for id in shed {
            let Some(mut def) = defs.iter().find(|d| d.service.id == id).cloned() else {
                continue;
            };
            def.service.shed = true;
            let running = matches!(
                self.manager.status(&def).await,
                Ok(Some(info)) if info.state == ContainerState::Running
            );
            let result = if running {
                self.manager.stop_service(&def).await
            } else {
                self.manager.sync_route(&def).await
            };
            if let Err(err) = result {
                warn!(service = %def.service.name, error = %err, "cannot re-assert a shed service");
            }
        }
    }

    /// Consumes the monitor's samples until `cancel`: [`Self::resume`] first, then
    /// [`Self::on_metrics`] for every new sample.
    pub async fn run(
        self: Arc<Self>,
        mut samples: watch::Receiver<Option<Arc<MetricsSnapshot>>>,
        cancel: CancellationToken,
    ) {
        self.resume().await;
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                changed = samples.changed() => {
                    if changed.is_err() {
                        return;
                    }
                }
            }
            let snapshot = samples.borrow_and_update().clone();
            if let Some(snapshot) = snapshot {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = self.on_metrics(&snapshot) => {}
                }
            }
        }
    }

    /// Feeds one metrics sample to the controller and executes its plan.
    pub async fn on_metrics(&self, snapshot: &MetricsSnapshot) {
        let Some(pressure) = snapshot.host.as_ref().and_then(Pressure::from_host_sample) else {
            return;
        };
        let _ops = self.ops.lock().await;
        let defs = match self.ports.workloads.services().await {
            Ok(defs) => defs,
            Err(err) => {
                warn!(error = %err, "cannot list services for shedding");
                return;
            }
        };
        let candidates = self.candidates(&defs, snapshot).await;
        let now = self.ports.clock.now();
        let plan = self.inner().controller.observe(pressure, &candidates, now);
        if plan.is_idle() {
            return;
        }
        if plan.transitioned() {
            info!(from = %plan.from, to = %plan.to, memory_percent = pressure.memory_percent, cpu_percent = pressure.cpu_percent, "shedding phase changed");
        }
        self.execute(plan, &defs).await;
    }

    /// Running services that shedding may stop, with their memory usage.
    async fn candidates(
        &self,
        defs: &[ServiceDefinition],
        snapshot: &MetricsSnapshot,
    ) -> Vec<ShedCandidate> {
        let mut candidates = Vec::new();
        for def in defs {
            let id = def.service.id;
            let deployed = matches!(self.manager.instance(def).await, Ok(Some(_)));
            let running = deployed
                && def.service.desired_state == DesiredState::Running
                && !self.is_shed(id)
                && !self.manager.is_deploying(id)
                && !self.manager.has_job(id);
            let memory_bytes = snapshot
                .services
                .iter()
                .find(|(s, _)| s.id == id)
                .and_then(|(_, sample)| sample.values.get(names::MEMORY_USAGE_BYTES))
                .map(|bytes| bytes.max(0.0).round())
                .and_then(float_to_u64);
            candidates.push(ShedCandidate {
                service: service_ref(def),
                tier: def.service.tier,
                memory_bytes,
                running,
            });
        }
        candidates
    }

    /// Persists the plan (write-ahead), stops and restores services, reports
    /// failures back to the controller, persists again and emits events.
    async fn execute(&self, plan: ShedPlan, defs: &[ServiceDefinition]) {
        self.persist().await;
        let find = |id: ServiceId| defs.iter().find(|d| d.service.id == id).cloned();
        let mut stopped = 0;
        for entry in &plan.stop {
            let Some(mut def) = find(entry.service.id) else {
                self.inner().controller.stop_failed(entry.service.id);
                continue;
            };
            def.service.shed = true;
            match self.manager.stop_service(&def).await {
                Ok(()) => {
                    stopped += 1;
                    info!(service = %entry.service, tier = %entry.tier, "service shed");
                }
                Err(err) => {
                    warn!(service = %entry.service, error = %err, "cannot shed service");
                    self.inner().controller.stop_failed(entry.service.id);
                }
            }
        }
        for entry in &plan.restore {
            let def =
                find(entry.service.id).filter(|d| d.service.desired_state == DesiredState::Running);
            let Some(mut def) = def else {
                info!(service = %entry.service, "shed service no longer wants to run; not restored");
                continue;
            };
            def.service.shed = false;
            match self.manager.start_service(&def).await {
                Ok(()) => info!(service = %entry.service, "service restored"),
                Err(AgentError::NotDeployed(_)) => {}
                Err(err) => {
                    warn!(service = %entry.service, error = %err, "cannot restore service; retrying later");
                    self.inner().controller.restore_failed(entry.clone());
                }
            }
        }
        self.persist().await;

        let state = self.inner().controller.snapshot().clone();
        let at = self.ports.clock.now();
        let mut events = Vec::new();
        if stopped > 0 {
            events.push(MonitorEvent::Shedding {
                active: true,
                services: state.shed.iter().map(|e| e.service.clone()).collect(),
                at,
            });
        }
        if plan.transitioned() && plan.to == zefir_domain::shedding::ShedPhase::Normal {
            events.push(MonitorEvent::Shedding {
                active: false,
                services: state.restored.clone(),
                at,
            });
        }
        for event in events {
            self.ports.link.event(&self.node, event).await;
        }
    }
}

#[allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "the value is a non-negative, rounded byte count; saturating casts are intended"
)]
fn float_to_u64(value: f64) -> Option<u64> {
    value.is_finite().then_some(value as u64)
}

fn service_ref(def: &ServiceDefinition) -> ServiceRef {
    ServiceRef {
        id: def.service.id,
        project: def.project.name.clone(),
        name: def.service.name.clone(),
    }
}

/// A [`WorkloadSource`] whose definitions carry the shedder's `shed` flag.
struct ShedAwareWorkloads {
    inner: Arc<dyn WorkloadSource>,
    shedder: Arc<Shedder>,
}

#[async_trait]
impl WorkloadSource for ShedAwareWorkloads {
    async fn services(&self) -> Result<Vec<ServiceDefinition>, AgentError> {
        let mut defs = self.inner.services().await?;
        for def in &mut defs {
            self.shedder.overlay(def);
        }
        Ok(defs)
    }
}
