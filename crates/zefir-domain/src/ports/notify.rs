//! Outbound notification ports: alert channels (Telegram, Discord, Slack) and the
//! external heartbeat (implemented in `zefir_adapters::notify`).

use async_trait::async_trait;
use thiserror::Error;

use crate::{Alert, ChannelConfig};

/// Failure to deliver a notification or heartbeat. Never carries credentials
/// (tokens, webhook URLs).
#[derive(Debug, Error)]
#[error("failed to deliver via {channel}: {message}")]
pub struct NotifyError {
    /// Channel kind (for example `telegram`) or `heartbeat`.
    pub channel: String,
    /// What went wrong.
    pub message: String,
}

/// Delivers alerts to an external channel.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait Notifier: Send + Sync {
    /// Sends one alert through `channel`.
    async fn send(&self, channel: &ChannelConfig, alert: &Alert) -> Result<(), NotifyError>;
}

/// Pings an external dead man's switch (Healthchecks.io, a Cloudflare Worker...),
/// which alerts when the pings stop.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait HeartbeatPinger: Send + Sync {
    /// Sends one ping.
    async fn ping(&self) -> Result<(), NotifyError>;
}
