//! Runtime events an agent reports to the Control Plane.

use std::fmt;
use std::time::Duration;

use super::HealthTransition;
use crate::{ProjectName, ServiceId, ServiceName, Timestamp};

/// Identifies a service in events and alerts.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServiceRef {
    /// Service id.
    pub id: ServiceId,
    /// Project name.
    pub project: ProjectName,
    /// Service name.
    pub name: ServiceName,
}

impl fmt::Display for ServiceRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/{}", self.project, self.name)
    }
}

/// Something the agent observed on its node. The Control Plane turns events into
/// alerts and streams them to live clients.
#[derive(Debug, Clone, PartialEq)]
pub enum MonitorEvent {
    /// A service's health state changed.
    HealthChanged {
        /// The service.
        service: ServiceRef,
        /// The change.
        transition: HealthTransition,
    },
    /// A service's container entered a crash loop.
    CrashLoopStarted {
        /// The service.
        service: ServiceRef,
        /// Crashes counted in the window.
        crashes: u32,
        /// The detection window.
        window: Duration,
        /// When it was detected.
        at: Timestamp,
    },
    /// A crash loop ended (no crash for a full window).
    CrashLoopRecovered {
        /// The service.
        service: ServiceRef,
        /// When it was detected.
        at: Timestamp,
    },
    /// Disk usage of a mount point crossed its threshold (up or back down).
    DiskUsage {
        /// Mount point.
        mount: String,
        /// Used space, percent.
        used_percent: f64,
        /// The alert threshold, percent.
        threshold: f64,
        /// `true` when the threshold was exceeded, `false` when usage recovered.
        raised: bool,
        /// When it was observed.
        at: Timestamp,
    },
    /// The health monitor restarted an unhealthy service.
    AutoRestarted {
        /// The service.
        service: ServiceRef,
        /// Attempt number since the service was last healthy.
        attempt: u32,
        /// The restart error, if it failed.
        error: Option<String>,
        /// When it happened.
        at: Timestamp,
    },
    /// Priority Shedding paused services (`active`) or restored them (M4 emits
    /// this; M3 only defines it and its alert).
    Shedding {
        /// `true` when shedding started or escalated, `false` when it ended.
        active: bool,
        /// The services that are paused (when active) or were restored.
        services: Vec<ServiceRef>,
        /// When it happened.
        at: Timestamp,
    },
}

impl MonitorEvent {
    /// Stable event type name (`health_changed`, `crash_loop`, ...).
    #[must_use]
    pub const fn kind(&self) -> &'static str {
        match self {
            Self::HealthChanged { .. } => "health_changed",
            Self::CrashLoopStarted { .. } => "crash_loop",
            Self::CrashLoopRecovered { .. } => "crash_loop_recovered",
            Self::DiskUsage { .. } => "disk_usage",
            Self::AutoRestarted { .. } => "auto_restarted",
            Self::Shedding { .. } => "shedding",
        }
    }

    /// When it happened.
    #[must_use]
    pub fn at(&self) -> Timestamp {
        match self {
            Self::HealthChanged { transition, .. } => transition.at,
            Self::CrashLoopStarted { at, .. }
            | Self::CrashLoopRecovered { at, .. }
            | Self::DiskUsage { at, .. }
            | Self::AutoRestarted { at, .. }
            | Self::Shedding { at, .. } => *at,
        }
    }
}
