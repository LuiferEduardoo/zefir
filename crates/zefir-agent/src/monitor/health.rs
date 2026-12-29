//! The health monitor: periodic probes of every running service.

use std::collections::HashSet;

use futures_util::future::join_all;
use tracing::{info, warn};
use zefir_domain::ProbeSpec;
use zefir_domain::monitor::{Backoff, HealthState, HealthTracker, MonitorEvent};
use zefir_domain::ports::{ContainerState, ProbeOutcome, ProbeTarget};

use super::{HealthEntry, Monitor, ServiceHealth, service_ref};
use crate::ServiceDefinition;

/// The probe of a service: its own, or a TCP probe on the public port. Internal
/// services without a probe (or a probe port) are not health-checked.
fn probe_spec(def: &ServiceDefinition) -> Option<ProbeSpec> {
    let mut spec = if let Some(spec) = &def.service.probe {
        spec.clone()
    } else {
        def.service.exposure.port()?;
        ProbeSpec::tcp()
    };
    spec.port = spec.port.or_else(|| def.service.exposure.port());
    spec.port.map(|_| spec)
}

impl Monitor {
    /// Probes every service whose probe interval elapsed, updates its health and
    /// reports transitions; with auto-restart enabled, restarts unhealthy
    /// services with exponential backoff. Also ends crash loops that went quiet.
    ///
    /// Stopped, shed and never-deployed services are skipped, and so are
    /// services being deployed (their health restarts from `unknown` afterwards).
    pub async fn check_health(&self) {
        let now = self.ports.clock.now();
        let definitions = match self.ports.workloads.services().await {
            Ok(defs) => defs,
            Err(err) => {
                warn!(error = %err, "cannot list services for health checks");
                return;
            }
        };
        let mut monitored = HashSet::new();
        let mut due = Vec::new();
        for def in definitions {
            if !def.should_run() || self.manager.is_deploying(def.service.id) {
                continue;
            }
            let Some(spec) = probe_spec(&def) else {
                continue;
            };
            let Ok(Some(instance)) = self.manager.instance(&def).await else {
                continue;
            };
            monitored.insert(def.service.id);
            let mut state = self.state();
            let entry = state
                .health
                .entry(def.service.id)
                .or_insert_with(|| HealthEntry {
                    service: service_ref(&def),
                    container: instance.container.clone(),
                    spec: spec.clone(),
                    tracker: HealthTracker::new(&spec, now),
                    next_probe: now,
                    backoff: Backoff::new(
                        self.options.restart_backoff,
                        self.options.restart_backoff_max,
                    ),
                });
            if entry.container != instance.container || entry.spec != spec {
                // A new release (or probe) went live: start over.
                entry.container.clone_from(&instance.container);
                entry.tracker = HealthTracker::new(&spec, now);
                entry.spec = spec.clone();
                entry.next_probe = now;
                entry.backoff.reset();
            }
            if entry.next_probe <= now {
                entry.next_probe = now.saturating_add(spec.interval);
                drop(state);
                due.push((def, instance.container, spec));
            }
        }
        self.state().health.retain(|id, _| monitored.contains(id));

        let outcomes = join_all(
            due.iter()
                .map(|(def, container, spec)| self.probe_once(def, container, spec)),
        )
        .await;

        let mut events = Vec::new();
        let mut restarts = Vec::new();
        {
            let mut state = self.state();
            let at = self.ports.clock.now();
            for ((def, _, _), outcome) in due.iter().zip(outcomes) {
                let Some(entry) = state.health.get_mut(&def.service.id) else {
                    continue;
                };
                if let Some(transition) = entry.tracker.observe(&outcome, at) {
                    info!(service = %entry.service, from = %transition.from, to = %transition.to, "health changed");
                    if transition.to == HealthState::Healthy {
                        entry.backoff.reset();
                    }
                    events.push(MonitorEvent::HealthChanged {
                        service: entry.service.clone(),
                        transition,
                    });
                }
                if self.options.auto_restart
                    && entry.tracker.state() == HealthState::Unhealthy
                    // A dump or a restore would break.
                    && !self.manager.has_job(def.service.id)
                    && entry.backoff.ready(at)
                {
                    entry.backoff.record_attempt(at);
                    restarts.push((def.clone(), entry.backoff.attempts()));
                }
            }
        }
        self.emit(events).await;

        self.restart(restarts).await;

        let recovered = self.tick_crash_loops(now);
        self.emit(recovered).await;
    }

    async fn restart(&self, restarts: Vec<(ServiceDefinition, u32)>) {
        for (def, attempt) in restarts {
            warn!(service = %def.service.name, attempt, "restarting unhealthy service");
            let error = self
                .manager
                .restart_service(&def)
                .await
                .err()
                .map(|e| e.to_string());
            self.emit(vec![MonitorEvent::AutoRestarted {
                service: service_ref(&def),
                attempt,
                error,
                at: self.ports.clock.now(),
            }])
            .await;
        }
    }

    async fn probe_once(
        &self,
        def: &ServiceDefinition,
        container: &str,
        spec: &ProbeSpec,
    ) -> ProbeOutcome {
        let info = match self.manager.runtime().inspect_container(container).await {
            Ok(Some(info)) => info,
            Ok(None) => return ProbeOutcome::Unhealthy(format!("container {container} is gone")),
            Err(err) => return ProbeOutcome::Unhealthy(format!("cannot inspect: {err}")),
        };
        if info.state != ContainerState::Running {
            return ProbeOutcome::Unhealthy(
                format!("container is {:?}", info.state).to_lowercase(),
            );
        }
        let network = self.manager.naming().project_network(&def.project.name);
        let (Some(address), Some(port)) = (
            info.addresses
                .get(&network)
                .or_else(|| info.addresses.values().next())
                .copied(),
            spec.port,
        ) else {
            return ProbeOutcome::Unhealthy("container has no address".to_owned());
        };
        self.ports
            .prober
            .probe(ProbeTarget { address, port }, spec)
            .await
    }

    /// The health of every monitored service, by project and name.
    #[must_use]
    pub fn health(&self) -> Vec<ServiceHealth> {
        let state = self.state();
        let mut list: Vec<_> = state
            .health
            .values()
            .map(|e| ServiceHealth {
                service: e.service.clone(),
                state: e.tracker.state(),
                since: e.tracker.since(),
                last_checked: e.tracker.last_checked(),
                last_error: e.tracker.last_error().map(str::to_owned),
                consecutive_failures: e.tracker.consecutive_failures(),
                restarts: e.backoff.attempts(),
                crash_looping: state
                    .crashes
                    .get(&e.service.id)
                    .is_some_and(|c| c.detector.is_looping()),
            })
            .collect();
        list.sort_by_key(|h| h.service.to_string());
        list
    }

    #[cfg(test)]
    pub(crate) fn next_probe(
        &self,
        id: zefir_domain::ServiceId,
    ) -> Option<zefir_domain::Timestamp> {
        self.state().health.get(&id).map(|e| e.next_probe)
    }
}
