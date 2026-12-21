//! Monitoring policies (milestone M3), all pure and driven by an injected clock:
//!
//! - [`HealthTracker`]: per-service health from consecutive probe results.
//! - [`CrashLoopDetector`]: too many crashes in a sliding window.
//! - [`LevelAlarm`]: threshold alarm with hysteresis (disk usage).
//! - [`HeartbeatMonitor`]: node liveness from heartbeats.
//! - [`Backoff`]: exponential backoff for automatic restarts.
//! - [`SampleRing`] and [`RollupAccumulator`]: the metrics store's building blocks.
//! - [`MonitorEvent`]: what an agent reports to the Control Plane.

mod alarm;
mod backoff;
mod crash_loop;
mod event;
mod health;
mod heartbeat;
mod metrics;

pub use alarm::{LevelAlarm, LevelTransition};
pub use backoff::Backoff;
pub use crash_loop::{CrashLoopDetector, CrashLoopPolicy, CrashLoopSignal};
pub use event::{MonitorEvent, ServiceRef};
pub use health::{HealthState, HealthTracker, HealthTransition};
pub use heartbeat::{HeartbeatMonitor, LivenessTransition, NodeLiveness};
pub use metrics::{
    Aggregate, MetricSeries, MetricSubject, MetricValues, MetricsQuery, Resolution, Rollup,
    RollupAccumulator, Sample, SampleRing, SeriesPoint, names,
};
