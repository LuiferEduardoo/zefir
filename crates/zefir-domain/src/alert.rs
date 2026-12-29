//! Alerts: the model, the alert manager (deduplication, cooldown, rate limiting,
//! resolution) and notification channels.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use crate::backup::{BackupRecord, JobKind};
use crate::monitor::{HealthState, MonitorEvent, ServiceRef};
use crate::{
    AlertChannelId, AlertId, DeploymentId, NodeName, SealedSecret, Timestamp, ValidationError,
};

/// How urgent an alert is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub enum Severity {
    /// Informational (for example "shedding ended").
    #[default]
    Info,
    /// Needs attention soon.
    Warning,
    /// Needs attention now.
    Critical,
}

impl Severity {
    /// Every severity, from least to most urgent.
    pub const ALL: [Self; 3] = [Self::Info, Self::Warning, Self::Critical];

    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
            Self::Critical => "critical",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Severity {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| {
                ValidationError::new("severity", s, "expected info, warning or critical")
            })
    }
}

/// What an alert is about (the alert catalog, see `docs/monitoring.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlertKind {
    /// A service failed its health checks.
    ServiceDown,
    /// A service's container keeps crashing.
    CrashLoop,
    /// A node stopped sending heartbeats.
    HeartbeatLost,
    /// A mount point is almost full.
    DiskUsage,
    /// A deployment failed before any release was live.
    DeployFailed,
    /// A deployment failed and the previous release kept serving.
    DeployRolledBack,
    /// The health monitor restarted an unhealthy service.
    ServiceRestarted,
    /// Priority Shedding paused services (M4).
    Shedding,
    /// A backup failed, was skipped or was lost, or a restore failed.
    BackupFailed,
    /// A test notification.
    Test,
}

impl AlertKind {
    /// Every kind.
    pub const ALL: [Self; 10] = [
        Self::ServiceDown,
        Self::CrashLoop,
        Self::HeartbeatLost,
        Self::DiskUsage,
        Self::DeployFailed,
        Self::DeployRolledBack,
        Self::ServiceRestarted,
        Self::Shedding,
        Self::BackupFailed,
        Self::Test,
    ];

    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ServiceDown => "service_down",
            Self::CrashLoop => "crash_loop",
            Self::HeartbeatLost => "heartbeat_lost",
            Self::DiskUsage => "disk_usage",
            Self::DeployFailed => "deploy_failed",
            Self::DeployRolledBack => "deploy_rolled_back",
            Self::ServiceRestarted => "service_restarted",
            Self::Shedding => "shedding",
            Self::BackupFailed => "backup_failed",
            Self::Test => "test",
        }
    }

    /// `true` for one-off events that never resolve (deploy failures, restarts,
    /// failed backups, tests); `false` for conditions that fire and later resolve.
    #[must_use]
    pub const fn is_oneshot(self) -> bool {
        matches!(
            self,
            Self::DeployFailed
                | Self::DeployRolledBack
                | Self::ServiceRestarted
                | Self::BackupFailed
                | Self::Test
        )
    }
}

impl fmt::Display for AlertKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for AlertKind {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| ValidationError::new("alert kind", s, "unknown kind"))
    }
}

/// Whether an alert reports a new problem or the end of one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum AlertStatus {
    /// The condition started (or a one-off event happened).
    Firing,
    /// The condition ended.
    Resolved,
}

impl AlertStatus {
    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Firing => "firing",
            Self::Resolved => "resolved",
        }
    }
}

/// A notification-worthy condition or event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alert {
    /// What it is about.
    pub kind: AlertKind,
    /// Urgency (a resolution keeps the severity of what it resolves).
    pub severity: Severity,
    /// Firing or resolved.
    pub status: AlertStatus,
    /// Identifies the condition: a resolution carries the fingerprint of the
    /// alert it resolves, and duplicates share it.
    pub fingerprint: String,
    /// The node concerned.
    pub node: Option<NodeName>,
    /// The service concerned.
    pub service: Option<ServiceRef>,
    /// One-line summary.
    pub title: String,
    /// Details. Never contains secret values.
    pub message: String,
    /// When it was detected.
    pub at: Timestamp,
}

fn minutes(d: Duration) -> u64 {
    d.as_secs().div_ceil(60)
}

impl Alert {
    fn new(kind: AlertKind, severity: Severity, fingerprint: String, at: Timestamp) -> Self {
        Self {
            kind,
            severity,
            status: AlertStatus::Firing,
            fingerprint,
            node: None,
            service: None,
            title: String::new(),
            message: String::new(),
            at,
        }
    }

    fn on(mut self, node: &NodeName, service: Option<&ServiceRef>) -> Self {
        self.node = Some(node.clone());
        self.service = service.cloned();
        self
    }

    fn text(mut self, title: impl Into<String>, message: impl Into<String>) -> Self {
        self.title = title.into();
        self.message = message.into();
        self
    }

    fn resolving(mut self, title: impl Into<String>, message: impl Into<String>) -> Self {
        self.status = AlertStatus::Resolved;
        self.text(title, message)
    }

    /// A service failed `unhealthy_threshold` consecutive health checks
    /// (`up = false`) or recovered (`up = true`, resolved).
    #[must_use]
    pub fn service_health(
        node: &NodeName,
        service: &ServiceRef,
        up: bool,
        reason: Option<&str>,
        at: Timestamp,
    ) -> Self {
        let alert = Self::new(
            AlertKind::ServiceDown,
            Severity::Critical,
            format!("service-down:{node}:{}", service.id),
            at,
        )
        .on(node, Some(service));
        if up {
            alert.resolving(
                format!("Service {service} is healthy again"),
                "Health checks pass again.",
            )
        } else {
            alert.text(
                format!("Service {service} is down"),
                format!(
                    "Health checks keep failing: {}",
                    reason.unwrap_or("no details")
                ),
            )
        }
    }

    /// A service entered (`looping = true`) or left a crash loop.
    #[must_use]
    pub fn crash_loop(
        node: &NodeName,
        service: &ServiceRef,
        looping: Option<(u32, Duration)>,
        at: Timestamp,
    ) -> Self {
        let alert = Self::new(
            AlertKind::CrashLoop,
            Severity::Critical,
            format!("crash-loop:{node}:{}", service.id),
            at,
        )
        .on(node, Some(service));
        match looping {
            Some((crashes, window)) => alert.text(
                format!("Service {service} is crash-looping"),
                format!(
                    "Its container crashed {crashes} times in {} minutes.",
                    minutes(window)
                ),
            ),
            None => alert.resolving(
                format!("Service {service} stopped crash-looping"),
                "No crash for a full detection window.",
            ),
        }
    }

    /// A node stopped sending heartbeats (`lost = true`) or came back.
    #[must_use]
    pub fn heartbeat(node: &NodeName, lost: bool, detail: &str, at: Timestamp) -> Self {
        let alert = Self::new(
            AlertKind::HeartbeatLost,
            Severity::Critical,
            format!("heartbeat-lost:{node}"),
            at,
        )
        .on(node, None);
        if lost {
            alert.text(format!("Node {node} stopped sending heartbeats"), detail)
        } else {
            alert.resolving(format!("Node {node} is sending heartbeats again"), detail)
        }
    }

    /// A mount point exceeded its usage threshold (`raised = true`) or recovered.
    #[must_use]
    pub fn disk_usage(
        node: &NodeName,
        mount: &str,
        used_percent: f64,
        threshold: f64,
        raised: bool,
        at: Timestamp,
    ) -> Self {
        let alert = Self::new(
            AlertKind::DiskUsage,
            Severity::Warning,
            format!("disk:{node}:{mount}"),
            at,
        )
        .on(node, None);
        let usage = format!("{mount} is {used_percent:.1}% full (threshold {threshold:.0}%).");
        if raised {
            alert.text(format!("Disk {mount} on {node} is almost full"), usage)
        } else {
            alert.resolving(format!("Disk {mount} on {node} has space again"), usage)
        }
    }

    /// A deployment failed on `node` (`None` when unknown). `rolled_back` is
    /// `true` when a previous release kept serving.
    ///
    /// The title names the node, and each node of a rollout has its own
    /// fingerprint (`deploy:<node>:<service>`), so the failures of one rollout
    /// on several nodes are each reported.
    #[must_use]
    pub fn deploy_failed(
        node: Option<&NodeName>,
        service: &ServiceRef,
        deployment: DeploymentId,
        error: &str,
        rolled_back: bool,
        at: Timestamp,
    ) -> Self {
        let on = node.map(|node| format!(" on {node}")).unwrap_or_default();
        let (kind, severity, title) = if rolled_back {
            (
                AlertKind::DeployRolledBack,
                Severity::Warning,
                format!("Deployment of {service}{on} rolled back"),
            )
        } else {
            (
                AlertKind::DeployFailed,
                Severity::Critical,
                format!("Deployment of {service}{on} failed"),
            )
        };
        let fingerprint = match node {
            Some(node) => format!("deploy:{node}:{}", service.id),
            None => format!("deploy:{}", service.id),
        };
        let mut alert = Self::new(kind, severity, fingerprint, at)
            .text(title, format!("Deployment {deployment}: {error}"));
        alert.node = node.cloned();
        alert.service = Some(service.clone());
        if rolled_back {
            alert
                .message
                .push_str(" The previous release keeps serving.");
        }
        alert
    }

    /// A backup of a service failed, was skipped or was lost, or a restore
    /// into it failed (critical: its database may be incomplete).
    #[must_use]
    pub fn backup_failed(node: Option<&NodeName>, record: &BackupRecord, at: Timestamp) -> Self {
        let service = ServiceRef {
            id: record.service_id,
            project: record.project.clone(),
            name: record.service.clone(),
        };
        let (what, severity) = match record.kind.job() {
            JobKind::Backup => ("Backup", Severity::Warning),
            JobKind::Restore => ("Restore", Severity::Critical),
        };
        let database = record.access.database_label();
        let on = node.map(|node| format!(" on {node}")).unwrap_or_default();
        let mut alert = Self::new(
            AlertKind::BackupFailed,
            severity,
            format!(
                "{}:{}:{}:{database}",
                record.kind.job().as_str(),
                record.node_id,
                record.service_id
            ),
            at,
        )
        .text(
            format!("{what} of {service} ({database}){on} failed"),
            record.error.as_deref().unwrap_or("unknown error"),
        );
        alert.node = node.cloned();
        alert.service = Some(service);
        alert
    }

    /// The health monitor restarted an unhealthy service.
    #[must_use]
    pub fn service_restarted(
        node: &NodeName,
        service: &ServiceRef,
        attempt: u32,
        error: Option<&str>,
        at: Timestamp,
    ) -> Self {
        let severity = if error.is_some() {
            Severity::Critical
        } else {
            Severity::Warning
        };
        let message = match error {
            Some(err) => format!("Automatic restart attempt {attempt} failed: {err}"),
            None => format!("Automatic restart attempt {attempt} after failed health checks."),
        };
        Self::new(
            AlertKind::ServiceRestarted,
            severity,
            format!("restart:{node}:{}", service.id),
            at,
        )
        .on(node, Some(service))
        .text(format!("Service {service} was restarted"), message)
    }

    /// Priority Shedding paused services (`active = true`, listing them) or
    /// restored them (resolved). Emitted by M4.
    #[must_use]
    pub fn shedding(node: &NodeName, active: bool, services: &[ServiceRef], at: Timestamp) -> Self {
        let list = if services.is_empty() {
            "none".to_owned()
        } else {
            services
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
        };
        let alert = Self::new(
            AlertKind::Shedding,
            Severity::Warning,
            format!("shedding:{node}"),
            at,
        )
        .on(node, None);
        if active {
            alert.text(
                format!("Shedding on {node}: services paused"),
                format!("Paused to protect the node: {list}."),
            )
        } else {
            alert.resolving(
                format!("Shedding on {node} ended"),
                format!("Restored services: {list}."),
            )
        }
    }

    /// A test notification.
    #[must_use]
    pub fn test(at: Timestamp) -> Self {
        Self::new(AlertKind::Test, Severity::Info, "test".to_owned(), at).text(
            "Zefir test notification",
            "If you can read this, the channel works.",
        )
    }

    /// The alert an agent event raises or resolves on `node`, if any.
    #[must_use]
    pub fn from_event(node: &NodeName, event: &MonitorEvent) -> Option<Self> {
        Some(match event {
            MonitorEvent::HealthChanged {
                service,
                transition,
            } => match (transition.from, transition.to) {
                (_, HealthState::Unhealthy) => Self::service_health(
                    node,
                    service,
                    false,
                    transition.reason.as_deref(),
                    transition.at,
                ),
                (HealthState::Unhealthy, HealthState::Healthy) => {
                    Self::service_health(node, service, true, None, transition.at)
                }
                _ => return None,
            },
            MonitorEvent::CrashLoopStarted {
                service,
                crashes,
                window,
                at,
            } => Self::crash_loop(node, service, Some((*crashes, *window)), *at),
            MonitorEvent::CrashLoopRecovered { service, at } => {
                Self::crash_loop(node, service, None, *at)
            }
            MonitorEvent::DiskUsage {
                mount,
                used_percent,
                threshold,
                raised,
                at,
            } => Self::disk_usage(node, mount, *used_percent, *threshold, *raised, *at),
            MonitorEvent::AutoRestarted {
                service,
                attempt,
                error,
                at,
            } => Self::service_restarted(node, service, *attempt, error.as_deref(), *at),
            MonitorEvent::Shedding {
                active,
                services,
                at,
            } => Self::shedding(node, *active, services, *at),
        })
    }
}

/// One entry of the alert history: a firing alert (or one-off event) and its
/// resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertRecord {
    /// Identifier.
    pub id: AlertId,
    /// The firing alert.
    pub alert: Alert,
    /// When the condition ended (one-off events are resolved when recorded).
    pub resolved_at: Option<Timestamp>,
    /// When channels were last notified about it.
    pub notified_at: Option<Timestamp>,
    /// Why no notification was sent for it, if suppressed.
    pub suppressed: Option<Suppression>,
}

/// Why the [`AlertManager`] held back a notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Suppression {
    /// The same condition is already firing.
    Duplicate,
    /// A resolution for a condition that is not firing.
    NotFiring,
    /// The condition's firing was itself not notified, so neither is its end.
    Unnotified,
    /// The same condition fired and was notified too recently (flapping).
    Cooldown,
    /// Too many notifications for this fingerprint in the rate-limit window.
    RateLimited,
}

impl Suppression {
    /// Every reason.
    pub const ALL: [Self; 5] = [
        Self::Duplicate,
        Self::NotFiring,
        Self::Unnotified,
        Self::Cooldown,
        Self::RateLimited,
    ];

    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Duplicate => "duplicate",
            Self::NotFiring => "not_firing",
            Self::Unnotified => "unnotified",
            Self::Cooldown => "cooldown",
            Self::RateLimited => "rate_limited",
        }
    }
}

impl FromStr for Suppression {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| ValidationError::new("suppression", s, "unknown reason"))
    }
}

/// Notification throttling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlertPolicy {
    /// Minimum time between two notified firings of the same fingerprint.
    pub cooldown: Duration,
    /// Maximum notifications per fingerprint within [`Self::rate_window`].
    pub rate_limit: u32,
    /// The rate-limit window.
    pub rate_window: Duration,
}

impl Default for AlertPolicy {
    fn default() -> Self {
        Self {
            cooldown: Duration::from_secs(300),
            rate_limit: 10,
            rate_window: Duration::from_secs(3_600),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Firing {
    notified: bool,
}

/// Decides which alerts reach the notification channels.
///
/// - **Dedupe**: a firing alert whose fingerprint is already firing is dropped.
/// - **Cooldown**: a condition that fires again within `cooldown` of its last
///   notified firing is recorded but not notified (flapping).
/// - **Rate limit**: at most `rate_limit` notifications per fingerprint per
///   `rate_window`.
/// - **Resolution**: resolving a firing alert notifies only if its firing was
///   notified; resolutions are never rate limited, so no alert stays open in a
///   channel.
#[derive(Debug, Clone, Default)]
pub struct AlertManager {
    policy: AlertPolicy,
    firing: HashMap<String, Firing>,
    sent: HashMap<String, VecDeque<Timestamp>>,
    last_fired: HashMap<String, Timestamp>,
}

impl AlertManager {
    /// A manager with no history.
    #[must_use]
    pub fn new(policy: AlertPolicy) -> Self {
        Self {
            policy,
            ..Self::default()
        }
    }

    /// Evaluates an alert at `now`: `Ok(())` means "notify".
    ///
    /// # Errors
    ///
    /// The [`Suppression`] reason when the alert must not be notified.
    pub fn evaluate(&mut self, alert: &Alert, now: Timestamp) -> Result<(), Suppression> {
        let fp = alert.fingerprint.as_str();
        let window = self.policy.rate_window;
        let sent = self.sent.entry(fp.to_owned()).or_default();
        while sent
            .front()
            .is_some_and(|t| now.duration_since(*t) >= window)
        {
            sent.pop_front();
        }
        let rate_limited = u32::try_from(sent.len()).unwrap_or(u32::MAX) >= self.policy.rate_limit;

        let decision = match alert.status {
            AlertStatus::Resolved => match self.firing.remove(fp) {
                None => Err(Suppression::NotFiring),
                Some(Firing { notified: false }) => Err(Suppression::Unnotified),
                Some(Firing { notified: true }) => Ok(()),
            },
            AlertStatus::Firing if alert.kind.is_oneshot() => {
                if rate_limited {
                    Err(Suppression::RateLimited)
                } else {
                    Ok(())
                }
            }
            AlertStatus::Firing => {
                if self.firing.contains_key(fp) {
                    return Err(Suppression::Duplicate);
                }
                let decision = if self
                    .last_fired
                    .get(fp)
                    .is_some_and(|t| now.duration_since(*t) < self.policy.cooldown)
                {
                    Err(Suppression::Cooldown)
                } else if rate_limited {
                    Err(Suppression::RateLimited)
                } else {
                    Ok(())
                };
                self.firing.insert(
                    fp.to_owned(),
                    Firing {
                        notified: decision.is_ok(),
                    },
                );
                if decision.is_ok() {
                    self.last_fired.insert(fp.to_owned(), now);
                }
                decision
            }
        };
        if decision.is_ok() {
            self.sent.entry(fp.to_owned()).or_default().push_back(now);
        }
        self.sent.retain(|_, v| !v.is_empty());
        decision
    }

    /// `true` while the fingerprint is firing.
    #[must_use]
    pub fn is_firing(&self, fingerprint: &str) -> bool {
        self.firing.contains_key(fingerprint)
    }
}

/// A notification service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ChannelKind {
    /// Telegram Bot API (`sendMessage`).
    Telegram,
    /// Discord webhook.
    Discord,
    /// Slack incoming webhook.
    Slack,
}

impl ChannelKind {
    /// Every kind.
    pub const ALL: [Self; 3] = [Self::Telegram, Self::Discord, Self::Slack];

    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Telegram => "telegram",
            Self::Discord => "discord",
            Self::Slack => "slack",
        }
    }
}

impl fmt::Display for ChannelKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ChannelKind {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|v| v.as_str() == s)
            .ok_or_else(|| {
                ValidationError::new("channel kind", s, "expected telegram, discord or slack")
            })
    }
}

/// Where and how to deliver notifications. Holds credentials (bot tokens and
/// webhook URLs are bearer secrets): it is sealed at rest and its `Debug` output
/// is redacted.
#[derive(Clone, PartialEq, Eq)]
pub enum ChannelConfig {
    /// Telegram bot.
    Telegram {
        /// Bot token from `@BotFather`.
        bot_token: String,
        /// Target chat id (user, group or channel).
        chat_id: String,
    },
    /// Discord webhook.
    Discord {
        /// `https://discord.com/api/webhooks/...`.
        webhook_url: String,
    },
    /// Slack incoming webhook.
    Slack {
        /// `https://hooks.slack.com/services/...`.
        webhook_url: String,
    },
}

impl fmt::Debug for ChannelConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ChannelConfig::{}(<redacted>)", self.kind())
    }
}

/// `true` for `https://` URLs, and `http://` on loopback (local relays, tests).
fn acceptable_url(url: &str) -> bool {
    if let Some(rest) = url.strip_prefix("https://") {
        return !rest.is_empty() && !rest.contains(char::is_whitespace);
    }
    let Some(rest) = url.strip_prefix("http://") else {
        return false;
    };
    let authority = rest.split('/').next().unwrap_or_default();
    let host = authority
        .rsplit_once(':')
        .map_or(authority, |(host, _)| host);
    matches!(host, "127.0.0.1" | "localhost" | "[::1]")
}

impl ChannelConfig {
    /// The service it delivers to.
    #[must_use]
    pub const fn kind(&self) -> ChannelKind {
        match self {
            Self::Telegram { .. } => ChannelKind::Telegram,
            Self::Discord { .. } => ChannelKind::Discord,
            Self::Slack { .. } => ChannelKind::Slack,
        }
    }

    /// Checks the configuration is usable.
    ///
    /// # Errors
    ///
    /// A [`ValidationError`] (never echoing the secret) for an empty token or chat
    /// id, or a webhook URL that is not `https://` (plain `http://` is accepted on
    /// loopback only).
    pub fn validate(&self) -> Result<(), ValidationError> {
        match self {
            Self::Telegram { bot_token, chat_id } => {
                if bot_token.trim().is_empty()
                    || bot_token.contains(['/', ' '])
                    || chat_id.trim().is_empty()
                {
                    return Err(ValidationError::new(
                        "telegram channel",
                        "<redacted>",
                        "bot_token and chat_id are required",
                    ));
                }
            }
            Self::Discord { webhook_url } | Self::Slack { webhook_url } => {
                if !acceptable_url(webhook_url) {
                    return Err(ValidationError::new(
                        "webhook url",
                        "<redacted>",
                        "must be an https:// URL (http:// only on loopback)",
                    ));
                }
            }
        }
        Ok(())
    }

    /// A non-secret description of the destination (for listings).
    #[must_use]
    pub fn summary(&self) -> String {
        match self {
            Self::Telegram { chat_id, .. } => format!("chat {chat_id}"),
            Self::Discord { webhook_url } | Self::Slack { webhook_url } => {
                let host = webhook_url
                    .split_once("://")
                    .map_or("", |(_, rest)| rest)
                    .split('/')
                    .next()
                    .unwrap_or_default();
                format!("webhook on {host}")
            }
        }
    }
}

/// A configured notification destination. Its [`ChannelConfig`] is stored sealed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertChannel {
    /// Identifier.
    pub id: AlertChannelId,
    /// Unique name.
    pub name: String,
    /// Delivery service.
    pub kind: ChannelKind,
    /// Disabled channels receive nothing (test notifications excepted).
    pub enabled: bool,
    /// Alerts below this severity are not sent to this channel.
    pub min_severity: Severity,
    /// Non-secret description of the destination ([`ChannelConfig::summary`]).
    pub summary: String,
    /// The sealed [`ChannelConfig`].
    pub sealed: SealedSecret,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last update time.
    pub updated_at: Timestamp,
}

impl AlertChannel {
    /// Maximum name length.
    pub const MAX_NAME_LEN: usize = 64;

    /// Validates a channel name.
    ///
    /// # Errors
    ///
    /// A [`ValidationError`] for empty, over-long or control-character names.
    pub fn validate_name(name: &str) -> Result<(), ValidationError> {
        if name.trim().is_empty()
            || name.chars().count() > Self::MAX_NAME_LEN
            || name.chars().any(char::is_control)
        {
            return Err(ValidationError::new(
                "channel name",
                name,
                "must be 1 to 64 printable characters",
            ));
        }
        Ok(())
    }

    /// The associated data binding a sealed configuration to its channel.
    #[must_use]
    pub fn associated_data(id: AlertChannelId) -> Vec<u8> {
        format!("zefir:alert-channel:v1:{id}").into_bytes()
    }

    /// `true` if the channel should receive `alert`.
    #[must_use]
    pub fn accepts(&self, alert: &Alert) -> bool {
        self.enabled && alert.severity >= self.min_severity
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::monitor::HealthTransition;
    use crate::{ProjectName, ServiceId, ServiceName};

    fn at(secs: i64) -> Timestamp {
        Timestamp::from_millis(secs * 1_000)
    }

    fn node() -> NodeName {
        NodeName::new("prod-1").unwrap()
    }

    fn svc() -> ServiceRef {
        ServiceRef {
            id: ServiceId::generate(),
            project: ProjectName::new("shop").unwrap(),
            name: ServiceName::new("api").unwrap(),
        }
    }

    fn down(s: &ServiceRef, t: i64) -> Alert {
        Alert::service_health(&node(), s, false, Some("HTTP 500"), at(t))
    }

    fn up(s: &ServiceRef, t: i64) -> Alert {
        Alert::service_health(&node(), s, true, None, at(t))
    }

    #[test]
    fn dedupes_firing_alerts_and_notifies_their_resolution() {
        let s = svc();
        let mut m = AlertManager::new(AlertPolicy::default());
        assert_eq!(m.evaluate(&down(&s, 0), at(0)), Ok(()));
        assert!(m.is_firing(&down(&s, 0).fingerprint));
        assert_eq!(m.evaluate(&down(&s, 5), at(5)), Err(Suppression::Duplicate));
        assert_eq!(m.evaluate(&up(&s, 10), at(10)), Ok(()));
        assert_eq!(m.evaluate(&up(&s, 11), at(11)), Err(Suppression::NotFiring));
        // Different services are independent.
        assert_eq!(m.evaluate(&down(&svc(), 12), at(12)), Ok(()));
    }

    #[test]
    fn cooldown_suppresses_flapping_and_its_resolution() {
        let s = svc();
        let mut m = AlertManager::new(AlertPolicy {
            cooldown: Duration::from_secs(300),
            ..AlertPolicy::default()
        });
        assert_eq!(m.evaluate(&down(&s, 0), at(0)), Ok(()));
        assert_eq!(m.evaluate(&up(&s, 30), at(30)), Ok(()));
        assert_eq!(
            m.evaluate(&down(&s, 60), at(60)),
            Err(Suppression::Cooldown)
        );
        assert!(m.is_firing(&down(&s, 0).fingerprint));
        assert_eq!(
            m.evaluate(&up(&s, 90), at(90)),
            Err(Suppression::Unnotified)
        );
        assert_eq!(m.evaluate(&down(&s, 300), at(300)), Ok(()));
    }

    #[test]
    fn rate_limits_per_fingerprint_but_never_resolutions() {
        let s = svc();
        let mut m = AlertManager::new(AlertPolicy {
            cooldown: Duration::ZERO,
            rate_limit: 2,
            rate_window: Duration::from_secs(3_600),
        });
        assert_eq!(m.evaluate(&down(&s, 0), at(0)), Ok(()));
        assert_eq!(m.evaluate(&up(&s, 1), at(1)), Ok(()));
        assert_eq!(
            m.evaluate(&down(&s, 2), at(2)),
            Err(Suppression::RateLimited)
        );
        assert_eq!(m.evaluate(&up(&s, 3), at(3)), Err(Suppression::Unnotified));
        // The window slides.
        assert_eq!(m.evaluate(&down(&s, 3_601), at(3_601)), Ok(()));
        assert_eq!(m.evaluate(&up(&s, 3_602), at(3_602)), Ok(()));

        let deploy = |t| {
            Alert::deploy_failed(
                Some(&node()),
                &s,
                DeploymentId::generate(),
                "boom",
                true,
                at(t),
            )
        };
        assert_eq!(m.evaluate(&deploy(10), at(10)), Ok(()));
        assert_eq!(m.evaluate(&deploy(11), at(11)), Ok(()));
        assert_eq!(
            m.evaluate(&deploy(12), at(12)),
            Err(Suppression::RateLimited)
        );
        assert!(!m.is_firing(&deploy(12).fingerprint));
    }

    #[test]
    fn events_map_to_the_alert_catalog() {
        let s = svc();
        let n = node();
        let transition = |from, to| MonitorEvent::HealthChanged {
            service: s.clone(),
            transition: HealthTransition {
                from,
                to,
                at: at(1),
                reason: Some("timeout".into()),
            },
        };
        let fire = Alert::from_event(
            &n,
            &transition(HealthState::Healthy, HealthState::Unhealthy),
        )
        .unwrap();
        assert_eq!(
            (fire.kind, fire.status),
            (AlertKind::ServiceDown, AlertStatus::Firing)
        );
        assert!(fire.message.contains("timeout"));
        let resolve = Alert::from_event(
            &n,
            &transition(HealthState::Unhealthy, HealthState::Healthy),
        )
        .unwrap();
        assert_eq!(resolve.status, AlertStatus::Resolved);
        assert_eq!(resolve.fingerprint, fire.fingerprint);
        assert!(
            Alert::from_event(&n, &transition(HealthState::Unknown, HealthState::Healthy))
                .is_none()
        );

        let disk = Alert::from_event(
            &n,
            &MonitorEvent::DiskUsage {
                mount: "/".into(),
                used_percent: 91.25,
                threshold: 85.0,
                raised: true,
                at: at(2),
            },
        )
        .unwrap();
        assert_eq!(disk.kind, AlertKind::DiskUsage);
        assert!(disk.message.contains("91.2% full"), "{}", disk.message);

        let shed = Alert::from_event(
            &n,
            &MonitorEvent::Shedding {
                active: true,
                services: vec![s.clone()],
                at: at(3),
            },
        )
        .unwrap();
        assert!(shed.message.contains("shop/api"));
        let crash = Alert::crash_loop(&n, &s, Some((5, Duration::from_secs(600))), at(4));
        assert!(crash.message.contains("5 times in 10 minutes"));
        assert!(
            Alert::heartbeat(&n, true, "x", at(5))
                .fingerprint
                .ends_with("prod-1")
        );
    }

    #[test]
    fn channel_configs_are_validated_and_never_printed() {
        let telegram = ChannelConfig::Telegram {
            bot_token: "123:SECRET".into(),
            chat_id: "-100".into(),
        };
        telegram.validate().unwrap();
        assert!(!format!("{telegram:?}").contains("SECRET"));
        assert_eq!(telegram.summary(), "chat -100");
        let slack = ChannelConfig::Slack {
            webhook_url: "https://hooks.slack.com/services/T/B/SECRET".into(),
        };
        slack.validate().unwrap();
        assert_eq!(slack.summary(), "webhook on hooks.slack.com");
        for url in [
            "http://example.com/x",
            "ftp://x",
            "https://",
            "hooks.slack.com",
        ] {
            assert!(
                ChannelConfig::Discord {
                    webhook_url: url.into()
                }
                .validate()
                .is_err(),
                "{url}"
            );
        }
        assert!(
            ChannelConfig::Discord {
                webhook_url: "http://127.0.0.1:9000/hook".into()
            }
            .validate()
            .is_ok()
        );
        assert!(
            ChannelConfig::Telegram {
                bot_token: String::new(),
                chat_id: "1".into()
            }
            .validate()
            .is_err()
        );
        assert!(AlertChannel::validate_name("ops").is_ok());
        assert!(AlertChannel::validate_name(" ").is_err());
    }

    #[test]
    fn enums_round_trip() {
        for k in AlertKind::ALL {
            assert_eq!(k.as_str().parse::<AlertKind>().unwrap(), k);
        }
        for s in Severity::ALL {
            assert_eq!(s.as_str().parse::<Severity>().unwrap(), s);
        }
        for s in Suppression::ALL {
            assert_eq!(s.as_str().parse::<Suppression>().unwrap(), s);
        }
        for k in ChannelKind::ALL {
            assert_eq!(k.as_str().parse::<ChannelKind>().unwrap(), k);
        }
        assert!(Severity::Critical > Severity::Warning);
    }

    #[test]
    fn deploy_alerts_name_their_node() {
        let s = svc();
        let n = node();
        let other = NodeName::new("edge-2").unwrap();
        let id = DeploymentId::generate();
        let failed = Alert::deploy_failed(Some(&n), &s, id, "node offline", false, at(1));
        assert_eq!(failed.kind, AlertKind::DeployFailed);
        assert_eq!(failed.node.as_ref(), Some(&n));
        assert_eq!(failed.title, format!("Deployment of {s} on {n} failed"));
        let rolled = Alert::deploy_failed(Some(&other), &s, id, "probe failed", true, at(1));
        assert_eq!(
            rolled.title,
            format!("Deployment of {s} on edge-2 rolled back")
        );
        // One fingerprint per node: a rollout failing on two nodes is two alerts.
        assert_ne!(failed.fingerprint, rolled.fingerprint);
        let unknown = Alert::deploy_failed(None, &s, id, "boom", false, at(1));
        assert_eq!(unknown.title, format!("Deployment of {s} failed"));
        assert_eq!(unknown.fingerprint, format!("deploy:{}", s.id));
    }

    #[test]
    fn a_failed_restore_is_more_urgent_than_a_failed_backup() {
        use crate::backup::{BackupKind, JobStatus, test_record};
        let mut backup = test_record(BackupKind::Scheduled, JobStatus::Queued);
        backup.fail("pg_dump: no space left", at(1));
        let alert = Alert::backup_failed(Some(&node()), &backup, at(1));
        assert_eq!(
            (alert.kind, alert.severity),
            (AlertKind::BackupFailed, Severity::Warning)
        );
        assert_eq!(
            alert.title,
            format!("Backup of shop/db (app) on {} failed", node())
        );
        assert_eq!(alert.message, "pg_dump: no space left");
        let mut restore = test_record(BackupKind::Restore, JobStatus::Queued);
        restore.service_id = backup.service_id;
        restore.node_id = backup.node_id;
        restore.fail("boom", at(1));
        let critical = Alert::backup_failed(None, &restore, at(1));
        assert_eq!(critical.severity, Severity::Critical);
        assert_eq!(critical.title, "Restore of shop/db (app) failed");
        assert_ne!(critical.fingerprint, alert.fingerprint);
        assert!(AlertKind::BackupFailed.is_oneshot());
    }
}
