//! Alert routing, node liveness and the live event bus (the Control Plane side of
//! monitoring).
//!
//! Agents report through [`ControlLink`]; [`MonitoringHub`] implements it:
//!
//! - every report is published on a broadcast bus ([`LiveEvent`]) that the
//!   Server-Sent Events endpoint streams to live clients;
//! - events and deploy failures become [`Alert`]s, which the [`AlertManager`]
//!   dedupes, cools down and rate limits before they are recorded in the history
//!   and sent to every enabled channel that accepts their severity;
//! - heartbeats feed a [`HeartbeatMonitor`]; a node silent for `missed`
//!   intervals raises a "heartbeat lost" alert.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use zefir_agent::monitor::{ControlLink, Heartbeat, MetricsSnapshot};
use zefir_domain::backup::BackupRecord;
use zefir_domain::monitor::{
    HeartbeatMonitor, LivenessTransition, MonitorEvent, NodeLiveness, ServiceRef,
};
use zefir_domain::ports::{
    AlertChannelRepository, AlertQuery, AlertRepository, Clock, Notifier, SecretCipher,
};
use zefir_domain::{
    Alert, AlertChannel, AlertChannelId, AlertId, AlertManager, AlertPolicy, AlertRecord,
    AlertStatus, ChannelConfig, NodeName, SecretValue, Severity, Suppression, Timestamp,
    ValidationError,
};
use zeroize::Zeroizing;

use crate::app::AppError;

/// Capacity of the live event bus; slow subscribers skip what they missed.
const BUS_CAPACITY: usize = 512;

/// Something live clients are told about.
#[derive(Debug, Clone)]
pub enum LiveEvent {
    /// Fresh metrics of a node.
    Metrics(Arc<MetricsSnapshot>),
    /// An agent event.
    Monitor {
        /// The reporting node.
        node: NodeName,
        /// What happened.
        event: Arc<MonitorEvent>,
    },
    /// An alert fired or resolved.
    Alert {
        /// The history record.
        record: Arc<AlertRecord>,
        /// Whether this is the firing or the resolution.
        status: AlertStatus,
    },
    /// A backup or restore job changed.
    Backup {
        /// Its node.
        node: NodeName,
        /// Its new state.
        record: Arc<BackupRecord>,
    },
    /// A node's liveness changed.
    Liveness {
        /// The node.
        node: NodeName,
        /// `true` when lost, `false` when heartbeats resumed.
        lost: bool,
        /// When it was detected.
        at: Timestamp,
    },
}

/// Tunables of the hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubOptions {
    /// Notification throttling.
    pub policy: AlertPolicy,
    /// Expected interval between agent heartbeats.
    pub heartbeat_interval: Duration,
    /// Missed intervals before a node is lost.
    pub heartbeat_missed: std::num::NonZeroU32,
    /// The node of the embedded agent (all-in-one mode), named in deploy alerts.
    pub local_node: Option<NodeName>,
}

impl Default for HubOptions {
    fn default() -> Self {
        Self {
            policy: AlertPolicy::default(),
            heartbeat_interval: Duration::from_secs(5),
            heartbeat_missed: HeartbeatMonitor::DEFAULT_MISSED,
            local_node: None,
        }
    }
}

/// The ports of the hub.
#[derive(Clone)]
pub struct HubPorts {
    /// Alert history.
    pub alerts: Arc<dyn AlertRepository>,
    /// Notification channels.
    pub channels: Arc<dyn AlertChannelRepository>,
    /// Seals channel configurations.
    pub cipher: Arc<dyn SecretCipher>,
    /// Delivers notifications.
    pub notifier: Arc<dyn Notifier>,
    /// Time.
    pub clock: Arc<dyn Clock>,
}

/// A channel configuration as sent by API clients and sealed at rest.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase", deny_unknown_fields)]
pub enum ChannelConfigInput {
    /// Telegram bot.
    Telegram {
        /// Bot token.
        bot_token: String,
        /// Chat id (numbers are accepted as strings or numbers).
        #[serde(deserialize_with = "string_or_number")]
        chat_id: String,
    },
    /// Discord webhook.
    Discord {
        /// Webhook URL.
        webhook_url: String,
    },
    /// Slack incoming webhook.
    Slack {
        /// Webhook URL.
        webhook_url: String,
    },
}

impl std::fmt::Debug for ChannelConfigInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ChannelConfigInput(<redacted>)")
    }
}

fn string_or_number<'de, D: serde::Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        S(String),
        N(i64),
    }
    Ok(match Raw::deserialize(d)? {
        Raw::S(s) => s,
        Raw::N(n) => n.to_string(),
    })
}

impl From<ChannelConfigInput> for ChannelConfig {
    fn from(input: ChannelConfigInput) -> Self {
        match input {
            ChannelConfigInput::Telegram { bot_token, chat_id } => {
                Self::Telegram { bot_token, chat_id }
            }
            ChannelConfigInput::Discord { webhook_url } => Self::Discord { webhook_url },
            ChannelConfigInput::Slack { webhook_url } => Self::Slack { webhook_url },
        }
    }
}

impl From<&ChannelConfig> for ChannelConfigInput {
    fn from(config: &ChannelConfig) -> Self {
        match config.clone() {
            ChannelConfig::Telegram { bot_token, chat_id } => Self::Telegram { bot_token, chat_id },
            ChannelConfig::Discord { webhook_url } => Self::Discord { webhook_url },
            ChannelConfig::Slack { webhook_url } => Self::Slack { webhook_url },
        }
    }
}

/// Creates a channel.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelInput {
    /// Unique name.
    pub name: String,
    /// Where to deliver.
    pub config: ChannelConfigInput,
    /// Default `true`.
    #[serde(default = "enabled_default")]
    pub enabled: bool,
    /// Default `warning`.
    #[serde(default)]
    pub min_severity: Option<String>,
}

const fn enabled_default() -> bool {
    true
}

/// Changes a channel; absent fields are kept.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ChannelPatch {
    /// New name.
    pub name: Option<String>,
    /// New destination (replaces the sealed configuration).
    pub config: Option<ChannelConfigInput>,
    /// Enable or disable.
    pub enabled: Option<bool>,
    /// New minimum severity.
    pub min_severity: Option<String>,
}

/// Alert routing, liveness and the live bus. Implements [`ControlLink`] for
/// in-process agents.
pub struct MonitoringHub {
    ports: HubPorts,
    manager: Mutex<AlertManager>,
    liveness: Mutex<HeartbeatMonitor>,
    options: HubOptions,
    bus: broadcast::Sender<LiveEvent>,
    shutdown: CancellationToken,
}

impl std::fmt::Debug for MonitoringHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MonitoringHub")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl MonitoringHub {
    /// Wires a hub. `shutdown` ends live streams when the server stops.
    #[must_use]
    pub fn new(ports: HubPorts, options: HubOptions, shutdown: CancellationToken) -> Self {
        Self {
            ports,
            manager: Mutex::new(AlertManager::new(options.policy)),
            liveness: Mutex::new(HeartbeatMonitor::new(
                options.heartbeat_interval,
                options.heartbeat_missed,
            )),
            options,
            bus: broadcast::channel(BUS_CAPACITY).0,
            shutdown,
        }
    }

    /// Resolves alerts left open by a previous run: conditions are re-detected
    /// from scratch, so a still-failing service fires again.
    ///
    /// # Errors
    ///
    /// Persistence failures.
    pub async fn startup(&self) -> Result<u64, AppError> {
        let closed = self
            .ports
            .alerts
            .resolve_all_open(self.ports.clock.now())
            .await?;
        if closed > 0 {
            info!(count = closed, "closed alerts left open by a previous run");
        }
        Ok(closed)
    }

    /// Starts the liveness check loop.
    pub fn spawn(self: &Arc<Self>, tasks: &mut JoinSet<()>, cancel: &CancellationToken) {
        let me = Arc::clone(self);
        let cancel = cancel.clone();
        tasks.spawn(async move {
            let mut ticker = tokio::time::interval(me.options.heartbeat_interval);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tokio::select! {
                    () = cancel.cancelled() => return,
                    _ = ticker.tick() => me.check_heartbeats().await,
                }
            }
        });
    }

    /// Subscribes to live events.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<LiveEvent> {
        self.bus.subscribe()
    }

    /// Cancelled when the server shuts down (live streams end).
    #[must_use]
    pub fn shutdown_token(&self) -> &CancellationToken {
        &self.shutdown
    }

    fn publish(&self, event: LiveEvent) {
        // No subscriber is not an error.
        let _ = self.bus.send(event);
    }

    /// Tells live clients that a backup job of `node` changed.
    pub fn backup_changed(&self, node: &NodeName, record: &BackupRecord) {
        self.publish(LiveEvent::Backup {
            node: node.clone(),
            record: Arc::new(record.clone()),
        });
    }

    /// Detects nodes that stopped sending heartbeats.
    pub async fn check_heartbeats(&self) {
        let now = self.ports.clock.now();
        let lost = self
            .liveness
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .check(now);
        for transition in lost {
            if let LivenessTransition::Lost { node, last_seen } = transition {
                warn!(node = %node, "node heartbeat lost");
                self.publish(LiveEvent::Liveness {
                    node: node.clone(),
                    lost: true,
                    at: now,
                });
                let silent = now.duration_since(last_seen).as_secs();
                let detail = format!("No heartbeat for {silent} s.");
                self.dispatch(Alert::heartbeat(&node, true, &detail, now))
                    .await;
            }
        }
    }

    /// Every node that sent a heartbeat, by name.
    #[must_use]
    pub fn nodes(&self) -> Vec<(NodeName, NodeLiveness)> {
        self.liveness
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .nodes()
            .map(|(n, l)| (n.clone(), *l))
            .collect()
    }

    /// Reports a failed deployment. `rolled_back` is `true` when a previous
    /// release kept serving.
    pub async fn deploy_failed(
        &self,
        service: &ServiceRef,
        deployment: &zefir_domain::Deployment,
        rolled_back: bool,
    ) {
        let node = self.options.local_node.clone();
        self.deploy_failed_on(node.as_ref(), service, deployment, rolled_back)
            .await;
    }

    /// Reports a failed deployment that ran on `node` (a remote node, or
    /// `None` when unknown).
    pub async fn deploy_failed_on(
        &self,
        node: Option<&NodeName>,
        service: &ServiceRef,
        deployment: &zefir_domain::Deployment,
        rolled_back: bool,
    ) {
        let error = deployment.error.as_deref().unwrap_or("unknown error");
        let at = deployment
            .finished_at
            .unwrap_or_else(|| self.ports.clock.now());
        self.dispatch(Alert::deploy_failed(
            node,
            service,
            deployment.id,
            error,
            rolled_back,
            at,
        ))
        .await;
    }

    /// Raises an alert from outside the agent (M4 shedding, tests).
    pub async fn raise(&self, alert: Alert) -> Option<AlertRecord> {
        self.dispatch(alert).await
    }

    /// Runs an alert through the manager, records it and notifies channels.
    /// Persistence and delivery failures are logged, never propagated: alerting
    /// must not break the caller.
    async fn dispatch(&self, alert: Alert) -> Option<AlertRecord> {
        let now = self.ports.clock.now();
        let decision = self
            .manager
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .evaluate(&alert, now);
        if matches!(
            decision,
            Err(Suppression::Duplicate | Suppression::NotFiring)
        ) {
            return None;
        }
        let notified_at = match decision {
            Ok(()) => (self.notify(&alert, false).await > 0).then_some(now),
            Err(_) => None,
        };
        let status = alert.status;
        let record = match status {
            AlertStatus::Firing => {
                let record = AlertRecord {
                    id: AlertId::generate(),
                    resolved_at: alert.kind.is_oneshot().then_some(alert.at),
                    notified_at,
                    suppressed: decision.err(),
                    alert,
                };
                if let Err(err) = self.ports.alerts.insert(&record).await {
                    warn!(error = %err, "cannot record alert");
                }
                record
            }
            AlertStatus::Resolved => {
                if let Err(err) = self
                    .ports
                    .alerts
                    .resolve(&alert.fingerprint, alert.at, notified_at)
                    .await
                {
                    warn!(error = %err, "cannot record alert resolution");
                }
                AlertRecord {
                    id: AlertId::generate(),
                    resolved_at: Some(alert.at),
                    notified_at,
                    suppressed: decision.err(),
                    alert,
                }
            }
        };
        info!(kind = %record.alert.kind, status = status.as_str(), fingerprint = %record.alert.fingerprint, notified = record.notified_at.is_some(), "alert");
        let record = Arc::new(record);
        self.publish(LiveEvent::Alert {
            record: Arc::clone(&record),
            status,
        });
        Some((*record).clone())
    }

    /// Sends `alert` to every accepting channel (or every channel when `force`);
    /// returns how many deliveries succeeded.
    async fn notify(&self, alert: &Alert, force: bool) -> usize {
        let channels = match self.ports.channels.list().await {
            Ok(channels) => channels,
            Err(err) => {
                warn!(error = %err, "cannot list alert channels");
                return 0;
            }
        };
        let mut delivered = 0;
        for channel in channels.iter().filter(|c| force || c.accepts(alert)) {
            match self.deliver(channel, alert).await {
                Ok(()) => delivered += 1,
                Err(err) => {
                    warn!(channel = %channel.name, error = %err, "notification failed");
                }
            }
        }
        delivered
    }

    async fn deliver(&self, channel: &AlertChannel, alert: &Alert) -> Result<(), AppError> {
        let config = self.open(channel)?;
        self.ports
            .notifier
            .send(&config, alert)
            .await
            .map_err(|e| AppError::Upstream(e.to_string()))
    }

    fn seal(
        &self,
        id: AlertChannelId,
        config: &ChannelConfig,
    ) -> Result<zefir_domain::SealedSecret, AppError> {
        let json = Zeroizing::new(
            serde_json::to_string(&ChannelConfigInput::from(config))
                .map_err(|e| AppError::Internal(e.to_string()))?,
        );
        Ok(self.ports.cipher.seal(
            &SecretValue::new(json.as_bytes()),
            &AlertChannel::associated_data(id),
        )?)
    }

    fn open(&self, channel: &AlertChannel) -> Result<ChannelConfig, AppError> {
        let plain = self
            .ports
            .cipher
            .open(&channel.sealed, &AlertChannel::associated_data(channel.id))?;
        let input: ChannelConfigInput = serde_json::from_slice(plain.expose())
            .map_err(|e| AppError::Internal(format!("corrupt channel configuration: {e}")))?;
        Ok(input.into())
    }

    // --- Channels --------------------------------------------------------------

    /// Every channel, by name.
    ///
    /// # Errors
    ///
    /// Persistence failures.
    pub async fn channels(&self) -> Result<Vec<AlertChannel>, AppError> {
        Ok(self.ports.channels.list().await?)
    }

    async fn channel(&self, id: &str) -> Result<AlertChannel, AppError> {
        let id: AlertChannelId = id.parse()?;
        self.ports
            .channels
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("alert channel `{id}`")))
    }

    /// Creates a channel; its configuration is sealed.
    ///
    /// # Errors
    ///
    /// `Invalid` name, severity or configuration; `Conflict` duplicate name.
    pub async fn create_channel(&self, input: ChannelInput) -> Result<AlertChannel, AppError> {
        AlertChannel::validate_name(&input.name)?;
        let config = ChannelConfig::from(input.config);
        config.validate()?;
        let min_severity = severity(input.min_severity.as_deref())?;
        let id = AlertChannelId::generate();
        let now = self.ports.clock.now();
        let channel = AlertChannel {
            id,
            name: input.name.trim().to_owned(),
            kind: config.kind(),
            enabled: input.enabled,
            min_severity,
            summary: config.summary(),
            sealed: self.seal(id, &config)?,
            created_at: now,
            updated_at: now,
        };
        self.ports.channels.insert(&channel).await?;
        info!(channel = %channel.name, kind = %channel.kind, "alert channel created");
        Ok(channel)
    }

    /// Changes a channel.
    ///
    /// # Errors
    ///
    /// `NotFound`, `Invalid`, `Conflict` duplicate name.
    pub async fn update_channel(
        &self,
        id: &str,
        patch: ChannelPatch,
    ) -> Result<AlertChannel, AppError> {
        let mut channel = self.channel(id).await?;
        if let Some(name) = patch.name {
            AlertChannel::validate_name(&name)?;
            name.trim().clone_into(&mut channel.name);
        }
        if let Some(config) = patch.config {
            let config = ChannelConfig::from(config);
            config.validate()?;
            channel.kind = config.kind();
            channel.summary = config.summary();
            channel.sealed = self.seal(channel.id, &config)?;
        }
        if let Some(enabled) = patch.enabled {
            channel.enabled = enabled;
        }
        if patch.min_severity.is_some() {
            channel.min_severity = severity(patch.min_severity.as_deref())?;
        }
        channel.updated_at = self.ports.clock.now();
        self.ports.channels.update(&channel).await?;
        Ok(channel)
    }

    /// Deletes a channel.
    ///
    /// # Errors
    ///
    /// `NotFound`.
    pub async fn delete_channel(&self, id: &str) -> Result<(), AppError> {
        let channel = self.channel(id).await?;
        self.ports.channels.delete(channel.id).await?;
        info!(channel = %channel.name, "alert channel deleted");
        Ok(())
    }

    /// Sends a test notification through one channel (even when disabled).
    ///
    /// # Errors
    ///
    /// `NotFound`, or `Upstream` with the delivery error (never credentials).
    pub async fn test_channel(&self, id: &str) -> Result<(), AppError> {
        let channel = self.channel(id).await?;
        self.deliver(&channel, &Alert::test(self.ports.clock.now()))
            .await
    }

    /// The alert history, most recent first.
    ///
    /// # Errors
    ///
    /// Persistence failures.
    pub async fn alerts(&self, query: AlertQuery) -> Result<Vec<AlertRecord>, AppError> {
        Ok(self.ports.alerts.list(query).await?)
    }
}

fn severity(raw: Option<&str>) -> Result<Severity, ValidationError> {
    raw.map_or(Ok(Severity::Warning), str::parse)
}

#[async_trait]
impl ControlLink for MonitoringHub {
    async fn heartbeat(&self, beat: Heartbeat) {
        let restored = self
            .liveness
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .beat(&beat.node, beat.at);
        if let Some(LivenessTransition::Restored { node, silent_for }) = restored {
            info!(node = %node, "node heartbeat restored");
            self.publish(LiveEvent::Liveness {
                node: node.clone(),
                lost: false,
                at: beat.at,
            });
            let detail = format!("Heartbeats resumed after {} s.", silent_for.as_secs());
            self.dispatch(Alert::heartbeat(&node, false, &detail, beat.at))
                .await;
        }
    }

    async fn event(&self, node: &NodeName, event: MonitorEvent) {
        let alert = Alert::from_event(node, &event);
        self.publish(LiveEvent::Monitor {
            node: node.clone(),
            event: Arc::new(event),
        });
        if let Some(alert) = alert {
            self.dispatch(alert).await;
        }
    }

    async fn metrics(&self, snapshot: MetricsSnapshot) {
        self.publish(LiveEvent::Metrics(Arc::new(snapshot)));
    }
}
