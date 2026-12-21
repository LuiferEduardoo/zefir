//! Crash-loop detection from the container runtime's event stream.

use std::time::Duration;

use futures_util::StreamExt as _;
use tokio_util::sync::CancellationToken;
use tracing::{debug, warn};
use zefir_domain::monitor::{CrashLoopDetector, CrashLoopSignal, MonitorEvent, ServiceRef};
use zefir_domain::naming::labels;
use zefir_domain::ports::{ContainerEvent, ContainerEventKind, Labels};
use zefir_domain::{ProjectName, ServiceName, Timestamp};

use super::{CrashEntry, Monitor};

/// Wait before re-subscribing after the event stream ends or fails.
const RESUBSCRIBE_DELAY: Duration = Duration::from_secs(5);

/// The service a long-running Zefir container belongs to (`None` for migration
/// containers and unlabeled ones).
fn service_of(labels: &Labels) -> Option<ServiceRef> {
    if labels.get(labels::ROLE).map(String::as_str) != Some(labels::ROLE_SERVICE) {
        return None;
    }
    Some(ServiceRef {
        id: labels.get(labels::SERVICE_ID)?.parse().ok()?,
        project: ProjectName::new(labels.get(labels::PROJECT)?.as_str()).ok()?,
        name: ServiceName::new(labels.get(labels::SERVICE)?.as_str()).ok()?,
    })
}

impl Monitor {
    /// Consumes container events until `cancel`, re-subscribing after failures.
    pub(super) async fn watch_container_events(&self, cancel: &CancellationToken) {
        loop {
            let mut events = self.manager.runtime().events();
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    next = events.next() => match next {
                        Some(Ok(event)) => {
                            let reports = self.handle_container_event(&event);
                            self.emit(reports).await;
                        }
                        Some(Err(err)) => {
                            warn!(error = %err, "container event stream failed");
                            break;
                        }
                        None => break,
                    },
                }
            }
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(RESUBSCRIBE_DELAY) => {}
            }
        }
    }

    /// Feeds one container event to the crash-loop detectors.
    ///
    /// A `die` counts as a crash unless a `kill` or `stop` of the same container
    /// happened within `expected_exit_grace` before it (stops, restarts and
    /// deploy drains send those first). Returns the crash-loop start, if any.
    pub fn handle_container_event(&self, event: &ContainerEvent) -> Vec<MonitorEvent> {
        let Some(service) = service_of(&event.labels) else {
            return Vec::new();
        };
        let container = event.container_id.0.clone();
        let mut state = self.state();
        match &event.kind {
            ContainerEventKind::Stop => {
                state.stops.insert(container, event.at);
                Vec::new()
            }
            ContainerEventKind::Other(action) if action == "kill" => {
                state.stops.insert(container, event.at);
                Vec::new()
            }
            ContainerEventKind::Destroy => {
                state.stops.remove(&container);
                Vec::new()
            }
            ContainerEventKind::Die { exit_code } => {
                let grace = self.options.expected_exit_grace;
                if state
                    .stops
                    .remove(&container)
                    .is_some_and(|t| event.at.duration_since(t) <= grace)
                {
                    debug!(service = %service, "expected container exit");
                    return Vec::new();
                }
                debug!(service = %service, exit_code = ?exit_code, "container crashed");
                let policy = self.options.crash_loop;
                let entry = state
                    .crashes
                    .entry(service.id)
                    .or_insert_with(|| CrashEntry {
                        service: service.clone(),
                        detector: CrashLoopDetector::new(policy),
                    });
                match entry.detector.record_crash(event.at) {
                    Some(CrashLoopSignal::Started { crashes }) => {
                        warn!(service = %service, crashes, "crash loop detected");
                        vec![MonitorEvent::CrashLoopStarted {
                            service,
                            crashes,
                            window: policy.window,
                            at: event.at,
                        }]
                    }
                    _ => Vec::new(),
                }
            }
            _ => Vec::new(),
        }
    }

    /// Ends crash loops without a crash for a full window, and forgets idle
    /// detectors and stale stop marks.
    pub fn tick_crash_loops(&self, now: Timestamp) -> Vec<MonitorEvent> {
        let mut state = self.state();
        let mut events = Vec::new();
        for entry in state.crashes.values_mut() {
            if entry.detector.tick(now) == Some(CrashLoopSignal::Recovered) {
                events.push(MonitorEvent::CrashLoopRecovered {
                    service: entry.service.clone(),
                    at: now,
                });
            }
        }
        state.crashes.retain(|_, e| !e.detector.is_idle());
        let grace = self.options.expected_exit_grace;
        state.stops.retain(|_, t| now.duration_since(*t) <= grace);
        events
    }
}
