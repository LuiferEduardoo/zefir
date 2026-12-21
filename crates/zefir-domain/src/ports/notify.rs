//! The notification port (Telegram, Discord, Slack adapters arrive in milestone M3).

use async_trait::async_trait;
use thiserror::Error;

use crate::Timestamp;

/// How urgent an alert is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Severity {
    /// Informational (for example "shedding ended").
    Info,
    /// Needs attention soon.
    Warning,
    /// Needs attention now.
    Critical,
}

/// A notification sent to operators.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    /// Deduplication / rate-limit key (for example `service-down:shop/api`).
    pub key: String,
    /// Urgency.
    pub severity: Severity,
    /// One-line summary.
    pub title: String,
    /// Details. Must never contain secret values.
    pub body: String,
    /// When the condition was detected.
    pub at: Timestamp,
}

/// Failure to deliver a notification.
#[derive(Debug, Error)]
#[error("failed to deliver notification via {channel}: {message}")]
pub struct NotifyError {
    /// Channel name (for example `telegram`).
    pub channel: String,
    /// What went wrong.
    pub message: String,
}

/// Delivers alerts to an external channel.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Notifier: Send + Sync {
    /// Sends one alert.
    async fn send(&self, alert: &Alert) -> Result<(), NotifyError>;
}
