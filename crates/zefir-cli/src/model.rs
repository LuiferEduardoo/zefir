//! Typed shapes of the API responses the CLI renders (see `docs/api.md`).
//!
//! They only hold the fields the tables use and ignore unknown ones, so a newer
//! server keeps working with an older CLI. `--json` prints the raw responses
//! instead.

use std::collections::BTreeMap;

use serde::Deserialize;

/// A service named by its project: `{"id", "project", "name"}`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ServiceRef {
    /// Service id.
    #[serde(default)]
    pub id: String,
    /// Project name.
    pub project: String,
    /// Service name.
    pub name: String,
}

impl ServiceRef {
    /// `<project>/<name>`.
    #[must_use]
    pub fn label(&self) -> String {
        format!("{}/{}", self.project, self.name)
    }
}

/// A project.
#[derive(Debug, Clone, Deserialize)]
pub struct Project {
    /// Project name.
    pub name: String,
    /// Whether it has a private network.
    #[serde(default)]
    pub internal_network: bool,
    /// Creation time (ms).
    pub created_at: i64,
}

/// A service's readiness probe.
#[derive(Debug, Clone, Deserialize)]
pub struct Probe {
    /// `http` or `tcp`.
    pub kind: String,
    /// HTTP path.
    pub path: Option<String>,
    /// Probed port.
    pub port: Option<u16>,
    /// Interval between checks (ms).
    pub interval_ms: u64,
    /// Timeout of one check (ms).
    pub timeout_ms: u64,
    /// Successes required.
    pub healthy_threshold: u32,
}

/// A service.
#[derive(Debug, Clone, Deserialize)]
pub struct Service {
    /// Service id.
    pub id: String,
    /// Service name.
    pub name: String,
    /// Default image.
    pub image: String,
    /// `critical`, `normal` or `expendable`.
    pub tier: String,
    /// Public port, `None` for internal services.
    pub port: Option<u16>,
    /// Plain environment variable names.
    #[serde(default)]
    pub env: Vec<String>,
    /// Referenced secret keys.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Readiness probe.
    pub probe: Option<Probe>,
    /// Grace period before a stop is forced (s).
    pub stop_grace_secs: u64,
    /// Migration command.
    pub migrate_cmd: Option<Vec<String>>,
    /// `running` or `stopped`.
    pub desired_state: String,
    /// Whether Priority Shedding stopped it.
    #[serde(default)]
    pub shed: bool,
    /// Hostnames.
    #[serde(default)]
    pub domains: Vec<String>,
    /// Creation time (ms).
    pub created_at: i64,
    /// Last update (ms).
    pub updated_at: i64,
}

/// A masked secret (the value is never returned).
#[derive(Debug, Clone, Deserialize)]
pub struct Secret {
    /// Secret key.
    pub key: String,
    /// `project` or `service`.
    pub scope: String,
    /// Last update (ms).
    pub updated_at: i64,
}

/// The `202` answer to a deploy or rollback.
#[derive(Debug, Clone, Deserialize)]
pub struct Accepted {
    /// The new deployment.
    pub deployment_id: String,
    /// Its initial status.
    pub status: String,
}

/// A deployment.
#[derive(Debug, Clone, Deserialize)]
pub struct Deployment {
    /// Deployment id.
    pub id: String,
    /// Release id.
    pub release_id: String,
    /// Status (`queued` … `succeeded`, `failed`).
    pub status: String,
    /// `manual`, `webhook` or `rollback`.
    pub trigger: String,
    /// Start time (ms).
    pub started_at: i64,
    /// End time (ms), once finished.
    pub finished_at: Option<i64>,
    /// Why it failed.
    pub error: Option<String>,
    /// The pinned image (single-deployment responses only).
    pub image: Option<String>,
    /// The service (cross-service listings only).
    pub service: Option<ServiceRef>,
}

impl Deployment {
    /// Whether the deployment reached `succeeded` or `failed`.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.finished_at.is_some() || matches!(self.status.as_str(), "succeeded" | "failed")
    }
}

/// A deployment progress event.
#[derive(Debug, Clone, Deserialize)]
pub struct DeploymentEvent {
    /// The status entered.
    pub status: String,
    /// What happened.
    pub message: String,
    /// When (ms).
    pub at: i64,
}

/// A release (rollback target).
#[derive(Debug, Clone, Deserialize)]
pub struct Release {
    /// Release id.
    pub id: String,
    /// Image reference.
    pub image: String,
    /// Pinned digest, once pulled.
    pub digest: Option<String>,
    /// Creation time (ms).
    pub created_at: i64,
    /// When it went live (ms).
    pub deployed_at: Option<i64>,
}

/// A service's health (`GET /health` items, or one service's health, which
/// only has `state` and `monitored: false` when the service is not monitored).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Health {
    /// The service.
    pub service: Option<ServiceRef>,
    /// `unknown`, `healthy` or `unhealthy`.
    pub state: String,
    /// When the state began (ms).
    pub since: Option<i64>,
    /// Last check (ms).
    pub last_checked: Option<i64>,
    /// Last failure message.
    pub last_error: Option<String>,
    /// Consecutive failed checks.
    pub consecutive_failures: Option<u64>,
    /// Automatic restarts.
    pub restarts: Option<u64>,
    /// Whether it is crash-looping.
    pub crash_looping: bool,
    /// `false` when the service is not monitored (one-service endpoint).
    pub monitored: Option<bool>,
}

/// One aggregated metric value.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Aggregate {
    /// Average.
    pub avg: f64,
    /// Minimum.
    pub min: f64,
    /// Maximum.
    pub max: f64,
}

/// One point of a metric series.
#[derive(Debug, Clone, Deserialize)]
pub struct MetricPoint {
    /// Sample (or minute) time (ms).
    pub at: i64,
    /// Values by metric name.
    pub values: BTreeMap<String, Aggregate>,
}

/// A metric series.
#[derive(Debug, Clone, Deserialize)]
pub struct MetricSeries {
    /// `host` or `service:<id>`.
    pub subject: String,
    /// `raw` or `1m`.
    pub resolution: String,
    /// Points, oldest first.
    pub points: Vec<MetricPoint>,
}

/// An alert history record.
#[derive(Debug, Clone, Deserialize)]
pub struct Alert {
    /// Alert kind (`service_down`, …).
    pub kind: String,
    /// `info`, `warning` or `critical`.
    pub severity: String,
    /// `firing` or `resolved`.
    pub status: String,
    /// The node.
    pub node: Option<String>,
    /// The service, if any.
    pub service: Option<ServiceRef>,
    /// Short title.
    pub title: String,
    /// Raise time (ms).
    pub created_at: i64,
    /// Resolution time (ms).
    pub resolved_at: Option<i64>,
}

/// The last action of Priority Shedding.
#[derive(Debug, Clone, Deserialize)]
pub struct ShedAction {
    /// `stop`, `restore` or `release`.
    pub kind: String,
    /// When (ms).
    pub at: i64,
    /// The services acted on.
    #[serde(default)]
    pub services: Vec<ServiceRef>,
}

/// A shed service.
#[derive(Debug, Clone, Deserialize)]
pub struct ShedEntry {
    /// Service id.
    pub id: String,
    /// Project name.
    pub project: String,
    /// Service name.
    pub name: String,
    /// Its tier.
    pub tier: String,
    /// Shed since (ms).
    pub since: i64,
}

/// Priority Shedding status.
#[derive(Debug, Clone, Deserialize)]
pub struct ShedStatus {
    /// Whether the policy is enabled.
    pub enabled: bool,
    /// Whether automatic actions are paused.
    pub paused: bool,
    /// `normal`, `shedding_t3`, `shedding_t2` or `recovering`.
    pub phase: String,
    /// When the phase began (ms).
    pub since: i64,
    /// The last action.
    pub last_action: Option<ShedAction>,
    /// Shed services, in shed order.
    #[serde(default)]
    pub shed: Vec<ShedEntry>,
    /// Ids of services started by an operator while shed.
    #[serde(default)]
    pub pinned: Vec<String>,
    /// `config` or `api`.
    pub policy_source: String,
}

/// The user behind a principal.
#[derive(Debug, Clone, Deserialize)]
pub struct PrincipalUser {
    /// Username.
    pub username: String,
}

/// The token behind a principal.
#[derive(Debug, Clone, Deserialize)]
pub struct PrincipalToken {
    /// Token name.
    pub name: String,
}

/// The authenticated principal (`GET /auth/session`).
#[derive(Debug, Clone, Deserialize)]
pub struct Principal {
    /// `user` or `token`.
    pub kind: String,
    /// The user (a token's owner, when it has one).
    pub user: Option<PrincipalUser>,
    /// The token, for token principals.
    pub token: Option<PrincipalToken>,
    /// Granted scopes.
    #[serde(default)]
    pub scopes: Vec<String>,
    /// Expiry (ms).
    pub expires_at: Option<i64>,
}

/// The `data` of a `log` event.
#[derive(Debug, Clone, Deserialize)]
pub struct LogLine {
    /// `stdout` or `stderr`.
    pub stream: String,
    /// The line.
    pub line: String,
    /// Docker's timestamp (ms).
    pub at: Option<i64>,
}

/// The `data` of a log stream's `end` event.
#[derive(Debug, Clone, Deserialize)]
pub struct LogEnd {
    /// `eof` or `error`.
    pub reason: String,
    /// The error, for `error`.
    pub error: Option<String>,
}
