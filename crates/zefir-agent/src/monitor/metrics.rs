//! The metrics store: sampling, the ring buffer, rollups and queries.

use std::collections::HashSet;
use std::sync::Arc;

use tracing::{debug, warn};
use zefir_domain::Timestamp;
use zefir_domain::monitor::{
    LevelAlarm, LevelTransition, MetricSeries, MetricSubject, MetricsQuery, MonitorEvent,
    Resolution, Rollup, Sample, SampleRing, ServiceRef, names,
};
use zefir_domain::ports::HostMetrics;

use super::{MetricsSnapshot, Monitor, service_ref, subject};
use crate::AgentError;

impl Monitor {
    /// Takes one sample of the host and of every running service: feeds the ring
    /// buffer and the rollups (persisting closed buckets), evaluates disk alarms,
    /// publishes the sample to [`Monitor::samples`] and pushes a
    /// [`MetricsSnapshot`] to the Control Plane.
    pub async fn collect_metrics(&self) {
        let now = self.ports.clock.now();
        let host = match self.ports.metrics.host_metrics().await {
            Ok(metrics) => Some(metrics),
            Err(err) => {
                warn!(error = %err, "cannot read host metrics");
                None
            }
        };
        let definitions = match self.ports.workloads.services().await {
            Ok(defs) => defs,
            Err(err) => {
                warn!(error = %err, "cannot list services for metrics");
                Vec::new()
            }
        };
        let mut services = Vec::new();
        for def in definitions.iter().filter(|d| d.should_run()) {
            let Ok(Some(instance)) = self.manager.instance(def).await else {
                continue;
            };
            let runtime = self.manager.runtime();
            match runtime.stats(&instance.container).await {
                Ok(stats) => {
                    let mut sample = Sample::from_container(now, &stats);
                    // Docker's own restart count (restart policy); stats do not carry it.
                    if let Ok(Some(info)) = runtime.inspect_container(&instance.container).await {
                        #[allow(clippy::cast_precision_loss)] // A restart count is small.
                        sample
                            .values
                            .insert(names::RESTARTS.to_owned(), info.restart_count as f64);
                    }
                    services.push((service_ref(def), sample));
                }
                Err(err) => {
                    debug!(service = %def.service.name, error = %err, "no container stats");
                }
            }
        }
        let host_sample = host.as_ref().map(Sample::from_host);

        let (rollups, events) = self.record(now, host.as_ref(), host_sample.as_ref(), &services);

        if !rollups.is_empty()
            && let Err(err) = self.ports.rollups.upsert(&rollups).await
        {
            warn!(error = %err, "cannot persist metric rollups");
        }
        self.emit(events).await;
        let snapshot = MetricsSnapshot {
            node: self.options.node.clone(),
            at: now,
            host: host_sample,
            services,
        };
        self.samples.send_replace(Some(Arc::new(snapshot.clone())));
        self.ports.link.metrics(snapshot).await;
    }

    /// Feeds samples to the ring buffers, rollups and disk alarms; returns closed
    /// rollups and alarm events.
    fn record(
        &self,
        now: Timestamp,
        host: Option<&HostMetrics>,
        host_sample: Option<&Sample>,
        services: &[(ServiceRef, Sample)],
    ) -> (Vec<Rollup>, Vec<MonitorEvent>) {
        let mut state = self.state();
        let mut rollups: Vec<Rollup> = Vec::new();
        let mut events = Vec::new();
        if let (Some(metrics), Some(sample)) = (host, host_sample) {
            state.host.push(sample.clone());
            rollups.extend(state.rollups.add(MetricSubject::Host, sample));
            for disk in &metrics.disks {
                let alarm = state.disks.entry(disk.mount.clone()).or_insert_with(|| {
                    LevelAlarm::new(
                        self.options.disk_threshold_percent,
                        self.options.disk_clear_percent,
                    )
                });
                if let Some(transition) = alarm.observe(disk.used_percent()) {
                    let (used, raised) = match transition {
                        LevelTransition::Raised(v) => (v, true),
                        LevelTransition::Cleared(v) => (v, false),
                    };
                    events.push(MonitorEvent::DiskUsage {
                        mount: disk.mount.clone(),
                        used_percent: used,
                        threshold: alarm.trigger(),
                        raised,
                        at: metrics.at,
                    });
                }
            }
        }
        let capacity = self.ring_capacity();
        let live: HashSet<_> = services.iter().map(|(s, _)| s.id).collect();
        for (service, sample) in services {
            state
                .services
                .entry(service.id)
                .or_insert_with(|| SampleRing::new(capacity))
                .push(sample.clone());
            rollups.extend(state.rollups.add(subject(service.id), sample));
        }
        let gone: Vec<_> = state
            .rollups
            .subjects()
            .filter(|s| matches!(s, MetricSubject::Service(id) if !live.contains(id)))
            .copied()
            .collect();
        for s in gone {
            rollups.extend(state.rollups.close(s));
        }
        // Keep the ring of a stopped service until it ages out (its history
        // is still queryable), but drop rings whose newest sample is older
        // than the retention.
        let retention = self.options.ring_retention;
        state.services.retain(|id, ring| {
            live.contains(id)
                || ring
                    .latest()
                    .is_some_and(|s| now.duration_since(s.at) < retention)
        });
        (rollups, events)
    }

    /// Persists every open rollup bucket (on shutdown).
    pub async fn flush_rollups(&self) {
        let rollups = self.state().rollups.flush();
        if !rollups.is_empty()
            && let Err(err) = self.ports.rollups.upsert(&rollups).await
        {
            warn!(error = %err, "cannot persist metric rollups on shutdown");
        }
    }

    /// Answers a metrics query. Without an explicit resolution, ranges starting
    /// within the ring buffer's retention get raw samples, older ones rollups.
    ///
    /// # Errors
    ///
    /// The rollup repository's error.
    pub async fn metrics(&self, query: MetricsQuery) -> Result<MetricSeries, AgentError> {
        let now = self.ports.clock.now();
        let resolution = query.resolution.unwrap_or(
            if now.duration_since(query.from) <= self.options.ring_retention {
                Resolution::Raw
            } else {
                Resolution::Minute
            },
        );
        match resolution {
            Resolution::Raw => {
                let state = self.state();
                let ring = match query.subject {
                    MetricSubject::Host => Some(&state.host),
                    MetricSubject::Service(id) => state.services.get(&id),
                };
                Ok(MetricSeries::from_samples(
                    query.subject,
                    ring.into_iter()
                        .flat_map(|r: &SampleRing| r.range(query.from, query.to)),
                ))
            }
            Resolution::Minute => {
                let from = self.state().rollups.bucket_start(query.from);
                let rollups = self
                    .ports
                    .rollups
                    .range(query.subject, from, query.to)
                    .await?;
                Ok(MetricSeries::from_rollups(query.subject, rollups))
            }
        }
    }
}
