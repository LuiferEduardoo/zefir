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
    /// Display name, if set (older servers never send one).
    #[serde(default)]
    pub display_name: Option<String>,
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
    /// Command of the service containers (`None`: the image's `CMD`).
    #[serde(default)]
    pub command: Option<Vec<String>>,
    /// How clients connect (catalog databases).
    #[serde(default)]
    pub connection: Option<Connection>,
    /// `running` or `stopped`.
    pub desired_state: String,
    /// Whether Priority Shedding stopped it.
    #[serde(default)]
    pub shed: bool,
    /// Hostnames.
    #[serde(default)]
    pub domains: Vec<String>,
    /// The nodes it runs on (`node:<name>` or `tags:<a>,<b>`); `None` for the
    /// default node.
    #[serde(default)]
    pub placement: Option<String>,
    /// Where its image comes from (older servers send none: an image).
    #[serde(default)]
    pub source: Option<Source>,
    /// Its last build (services built from GitHub).
    #[serde(default)]
    pub last_build: Option<Build>,
    /// Mounted storage, in order.
    #[serde(default)]
    pub volumes: Vec<Volume>,
    /// `blue-green` or `stop-first` (absent from older servers).
    #[serde(default)]
    pub deploy_strategy: Option<String>,
    /// Each placed node's view of it (one-service responses only).
    #[serde(default)]
    pub instances: Vec<Instance>,
    /// Creation time (ms).
    pub created_at: i64,
    /// Last update (ms).
    pub updated_at: i64,
}

/// A service volume.
#[derive(Debug, Clone, Deserialize)]
pub struct Volume {
    /// A volume name or, when it starts with `/`, a host path (bind mount).
    pub source: String,
    /// Path inside the container.
    pub target: String,
    /// Mounted read-only.
    #[serde(default)]
    pub read_only: bool,
}

impl std::fmt::Display for Volume {
    /// Compose's short syntax: `source:target`, with `:ro` when read-only.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}", self.source, self.target)?;
        if self.read_only {
            f.write_str(":ro")?;
        }
        Ok(())
    }
}

/// One node's view of a service (`instances` of a service).
#[derive(Debug, Clone, Deserialize)]
pub struct Instance {
    /// Node name.
    pub node: String,
    /// `running`, `unmonitored`, `shed`, `offline` or `unknown`.
    pub state: String,
    /// The node's health state, for `running`.
    pub health: Option<String>,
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

/// A registry credential (the password is never returned).
#[derive(Debug, Clone, Deserialize)]
pub struct Registry {
    /// Normalized registry host.
    pub host: String,
    /// The account.
    pub username: String,
    /// Last update (ms).
    pub updated_at: i64,
}

/// A backup or a restore (`docs/api.md#backups`).
#[derive(Debug, Clone, Deserialize)]
pub struct Backup {
    /// Backup id.
    pub id: String,
    /// `scheduled`, `manual`, `pre_restore` or `restore`.
    pub kind: String,
    /// Project name, also after its deletion.
    pub project: String,
    /// Service name, also after its deletion.
    pub service: String,
    /// The node's name, `None` once it is gone.
    #[serde(default)]
    pub node: Option<String>,
    /// Database name; `None` for all of them.
    #[serde(default)]
    pub database: Option<String>,
    /// `local` or a destination's id.
    pub destination: String,
    /// The destination's name.
    #[serde(default)]
    pub destination_name: Option<String>,
    /// `queued`, `running`, `succeeded` or `failed`.
    pub status: String,
    /// What a running job is doing.
    #[serde(default)]
    pub phase: Option<String>,
    /// Compressed size in bytes.
    #[serde(default)]
    pub size: Option<u64>,
    /// Why it failed.
    #[serde(default)]
    pub error: Option<String>,
    /// When it was requested (ms).
    pub created_at: i64,
    /// When it ended (ms).
    #[serde(default)]
    pub finished_at: Option<i64>,
    /// Its file is still to be deleted.
    #[serde(default)]
    pub deleting: bool,
    /// Why the file could not be deleted yet.
    #[serde(default)]
    pub delete_error: Option<String>,
}

/// A backup policy.
#[derive(Debug, Clone, Deserialize)]
pub struct BackupPolicy {
    /// Policy id.
    pub id: String,
    /// `postgres`, `mysql`, `mariadb` or `mongodb`.
    pub engine: String,
    /// Database name; `None` for all of them.
    #[serde(default)]
    pub database: Option<String>,
    /// Database user.
    pub username: String,
    /// Name of the secret holding the password.
    pub password_key: String,
    /// `local` or a destination's id.
    pub destination: String,
    /// `manual`, `daily HH:MM` or `weekly <day> HH:MM` (UTC).
    pub schedule: String,
    /// Scheduled backups kept on each node.
    pub keep: u32,
    /// Next scheduled run (ms).
    #[serde(default)]
    pub next_run_at: Option<i64>,
}

/// What the server guesses about a service's database.
#[derive(Debug, Clone, Deserialize)]
pub struct BackupSuggestion {
    /// Engine of the image.
    #[serde(default)]
    pub engine: Option<String>,
    /// Database name.
    #[serde(default)]
    pub database: Option<String>,
    /// Database user.
    #[serde(default)]
    pub username: Option<String>,
    /// Name of the secret holding the password.
    #[serde(default)]
    pub password_key: Option<String>,
}

/// A backup destination (its secret key is never returned).
#[derive(Debug, Clone, Deserialize)]
pub struct BackupDestination {
    /// Destination id.
    pub id: String,
    /// Its name.
    pub name: String,
    /// URL of the S3 API.
    pub endpoint: String,
    /// Region.
    pub region: String,
    /// Bucket.
    pub bucket: String,
    /// Folder inside the bucket.
    #[serde(default)]
    pub prefix: Option<String>,
}

/// The `202` answer to a deploy or rollback.
#[derive(Debug, Clone, Deserialize)]
pub struct Accepted {
    /// The deployment on the first node.
    pub deployment_id: String,
    /// Its initial status.
    pub status: String,
    /// The whole rollout (absent from servers older than multi-server).
    pub rollout: Option<AcceptedRollout>,
}

/// The rollout of a `202` answer.
#[derive(Debug, Clone, Deserialize)]
pub struct AcceptedRollout {
    /// Rollout id.
    pub id: String,
    /// Aggregate status (`running`, `succeeded`, `partial`, `failed`).
    pub status: String,
    /// One deployment per node, by node name.
    #[serde(default)]
    pub deployments: Vec<AcceptedDeployment>,
}

/// One node's deployment in a `202` answer.
#[derive(Debug, Clone, Deserialize)]
pub struct AcceptedDeployment {
    /// Deployment id.
    pub deployment_id: String,
    /// Node name.
    pub node: Option<String>,
    /// Initial status.
    pub status: String,
    /// Why it failed at once (`node offline`).
    pub error: Option<String>,
}

/// A rollout (`GET /rollouts/{id}`).
#[derive(Debug, Clone, Deserialize)]
pub struct Rollout {
    /// Rollout id.
    pub id: String,
    /// `running`, `succeeded`, `partial` or `failed`.
    pub status: String,
    /// The service.
    pub service: ServiceRef,
    /// The release rolled out.
    pub release_id: String,
    /// Its image.
    pub image: String,
    /// `manual`, `webhook` or `rollback`.
    pub trigger: String,
    /// Start time (ms).
    pub started_at: i64,
    /// End time (ms), once every deployment finished.
    pub finished_at: Option<i64>,
    /// One deployment per node, by node name.
    #[serde(default)]
    pub deployments: Vec<Deployment>,
}

impl Rollout {
    /// Whether every deployment finished (`running` is the only active
    /// status).
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.status != "running"
    }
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
    /// The node's name (inside a rollout only).
    #[serde(default)]
    pub node: Option<String>,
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
    /// The redacted tail of a failed container's output (absent from older
    /// servers).
    #[serde(default)]
    pub output: Option<String>,
    /// When (ms).
    pub at: i64,
}

/// A commit a build was made from.
#[derive(Debug, Clone, Deserialize)]
pub struct Commit {
    /// Full SHA.
    pub sha: String,
    /// The first 12 characters.
    pub short_sha: String,
    /// Message.
    #[serde(default)]
    pub message: Option<String>,
    /// Author's name.
    #[serde(default)]
    pub author: Option<String>,
}

impl Commit {
    /// The first line of the message, or `-`.
    #[must_use]
    pub fn title(&self) -> &str {
        self.message
            .as_deref()
            .and_then(|m| m.lines().next())
            .unwrap_or("-")
    }
}

/// A build of a service's GitHub source.
#[derive(Debug, Clone, Deserialize)]
pub struct Build {
    /// Build id.
    pub id: String,
    /// The service built.
    pub service_id: String,
    /// `queued`, `fetching`, `building`, `succeeded`, `failed` or
    /// `cancelled`.
    pub status: String,
    /// `push` or `manual`.
    pub trigger: String,
    /// The commit.
    pub commit: Commit,
    /// Its branch.
    pub branch: String,
    /// Deploy once built.
    #[serde(default)]
    pub deploy: bool,
    /// Image tag.
    #[serde(default)]
    pub image: Option<String>,
    /// Image id the release pins.
    #[serde(default)]
    pub image_id: Option<String>,
    /// The rollout that deploys it.
    #[serde(default)]
    pub rollout_id: Option<String>,
    /// Why it failed (or why its deployment was not queued).
    #[serde(default)]
    pub error: Option<String>,
    /// Queued at (ms).
    pub created_at: i64,
    /// Started at (ms).
    #[serde(default)]
    pub started_at: Option<i64>,
    /// Finished at (ms).
    #[serde(default)]
    pub finished_at: Option<i64>,
}

impl Build {
    /// `true` once it can no longer change.
    #[must_use]
    pub fn is_finished(&self) -> bool {
        matches!(self.status.as_str(), "succeeded" | "failed" | "cancelled")
    }
}

/// The `end` event of a build log stream.
#[derive(Debug, Clone, Deserialize)]
pub struct BuildEnd {
    /// The build's final status.
    pub status: String,
    /// Its error, if any.
    #[serde(default)]
    pub error: Option<String>,
    /// The rollout deploying it, if any.
    #[serde(default)]
    pub rollout_id: Option<String>,
}

/// A service's source: `{"type": "image"}` or a GitHub repository.
#[derive(Debug, Clone, Deserialize)]
pub struct Source {
    /// `image` or `github`.
    #[serde(rename = "type")]
    pub kind: String,
    /// `owner/name` (GitHub).
    #[serde(default)]
    pub repository: Option<String>,
    /// Branch (GitHub).
    #[serde(default)]
    pub branch: Option<String>,
    /// Dockerfile path (GitHub).
    #[serde(default)]
    pub dockerfile: Option<String>,
    /// Build context (GitHub).
    #[serde(default)]
    pub context: Option<String>,
    /// Build and deploy every push (GitHub).
    #[serde(default)]
    pub auto_deploy: Option<bool>,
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
    /// The node it comes from (absent from servers older than
    /// multi-server).
    #[serde(default)]
    pub node: Option<String>,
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

/// A node's heartbeat as the monitoring hub sees it.
#[derive(Debug, Clone, Deserialize)]
pub struct Heartbeat {
    /// `online` or `lost`.
    pub status: String,
    /// Last heartbeat (ms).
    pub last_seen: i64,
}

/// A node (`GET /nodes` items; `DELETE /nodes/{node}` and
/// `PUT /nodes/{node}/tags` answer the same without `connected` and
/// `heartbeat`).
#[derive(Debug, Clone, Deserialize)]
pub struct Node {
    /// Node id.
    pub id: String,
    /// Node name.
    pub name: String,
    /// Its tags.
    #[serde(default)]
    pub tags: Vec<String>,
    /// `pending`, `online`, `offline` or `revoked`.
    pub status: String,
    /// Whether it is the Control Plane's own node.
    #[serde(default)]
    pub local: bool,
    /// Agent version, once connected.
    pub agent_version: Option<String>,
    /// Last session activity (ms).
    pub last_seen_at: Option<i64>,
    /// SHA-256 of its current certificate.
    pub cert_fingerprint: Option<String>,
    /// Expiry of its current certificate (ms).
    pub cert_not_after: Option<i64>,
    /// Enrollment time (ms).
    pub created_at: i64,
    /// Whether the Control Plane reaches it now.
    #[serde(default)]
    pub connected: Option<bool>,
    /// The monitoring hub's view.
    #[serde(default)]
    pub heartbeat: Option<Heartbeat>,
    /// Services placed on it (`GET /nodes/{node}` only).
    #[serde(default)]
    pub services: Vec<ServiceRef>,
}

/// An enrollment token (never its value, except in [`CreatedEnrollToken`]).
#[derive(Debug, Clone, Deserialize)]
pub struct EnrollToken {
    /// Token id.
    pub id: String,
    /// Name the enrolled node gets.
    pub node_name: Option<String>,
    /// Tags the enrolled node gets.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Creation time (ms).
    pub created_at: i64,
    /// Expiry (ms).
    pub expires_at: i64,
    /// When it enrolled a node (ms).
    pub used_at: Option<i64>,
}

/// The `201` answer to an enrollment token creation.
#[derive(Debug, Clone, Deserialize)]
pub struct CreatedEnrollToken {
    /// The token itself.
    #[serde(flatten)]
    pub token: EnrollToken,
    /// The secret value (`zfe_…`), shown only here.
    #[serde(rename = "token")]
    pub value: String,
    /// SHA-256 of the internal CA, pinned by the agent.
    pub ca_sha256: String,
    /// The Control Plane's gRPC URL, when configured.
    pub grpc_url: Option<String>,
    /// The `zefir-agent enroll` command line (`None` without a gRPC URL).
    pub install_command: Option<String>,
}

/// A text in every dashboard language.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Localized {
    /// English.
    #[serde(default)]
    pub en: String,
}

/// A catalog template.
#[derive(Debug, Clone, Deserialize)]
pub struct Template {
    /// Template id.
    pub id: String,
    /// Product name.
    pub name: String,
    /// Category.
    pub category: String,
    /// One sentence.
    pub description: Localized,
    /// What to do after deploying.
    #[serde(default)]
    pub notes: Option<Localized>,
    /// Website.
    #[serde(default)]
    pub website: String,
    /// Official docs.
    #[serde(default)]
    pub docs: String,
    /// Keywords.
    #[serde(default)]
    pub tags: Vec<String>,
    /// Whether deploying asks for a domain.
    #[serde(default)]
    pub needs_domain: bool,
    /// Values asked at creation.
    #[serde(default)]
    pub inputs: Vec<TemplateInput>,
    /// Names of the generated secrets.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Its services.
    #[serde(default)]
    pub services: Vec<TemplateService>,
}

impl Template {
    /// Whether `query` (lowercase) is in the id, name, description or tags.
    #[must_use]
    pub fn matches(&self, query: &str) -> bool {
        [&self.id, &self.name, &self.description.en]
            .into_iter()
            .chain(&self.tags)
            .any(|text| text.to_lowercase().contains(query))
    }
}

/// A value a template asks for.
#[derive(Debug, Clone, Deserialize)]
pub struct TemplateInput {
    /// Key (`--input key=value`).
    pub key: String,
    /// `text` or `email`.
    pub kind: String,
    /// Whether a value must be given.
    pub required: bool,
}

/// A service of a template.
#[derive(Debug, Clone, Deserialize)]
pub struct TemplateService {
    /// Name.
    pub name: String,
    /// Image.
    pub image: String,
    /// Container port.
    pub port: u16,
    /// Whether it gets the domain.
    pub public: bool,
    /// Services deployed before it.
    #[serde(default)]
    pub depends_on: Vec<String>,
}

/// The response of a template instantiation.
#[derive(Debug, Clone, Deserialize)]
pub struct Instantiation {
    /// The new project.
    pub project: Project,
    /// Its services.
    pub services: Vec<Service>,
    /// Generated values (shown once).
    #[serde(default)]
    pub secrets: Vec<GeneratedSecret>,
    /// Service names by dependency level.
    #[serde(default)]
    pub deploy_order: Vec<Vec<String>>,
}

/// A generated secret, in plaintext (instantiation response only).
#[derive(Clone, Deserialize)]
pub struct GeneratedSecret {
    /// Name in the template.
    pub name: String,
    /// The value.
    pub value: String,
    /// `<service>/<VARIABLE>` holding it.
    #[serde(default)]
    pub used_by: Vec<String>,
}

impl std::fmt::Debug for GeneratedSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GeneratedSecret")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// How clients of the project connect to a service.
#[derive(Debug, Clone, Deserialize)]
pub struct Connection {
    /// The URL with `<password>` in place of the password.
    pub url: String,
    /// The service secret holding the password.
    #[serde(default)]
    pub password_secret: Option<String>,
    /// The project secret holding the full URL.
    #[serde(default)]
    pub url_secret: Option<String>,
}

/// The preview of a Docker Compose file.
#[derive(Debug, Clone, Deserialize)]
pub struct ComposePreview {
    /// Names the plan for the import; absent if it cannot be imported.
    pub digest: Option<String>,
    /// What is in the way outside of the file.
    #[serde(default)]
    pub conflicts: Vec<String>,
    /// What there is to say about the file.
    #[serde(default)]
    pub findings: Vec<ComposeFinding>,
    /// Findings that were left out.
    #[serde(default)]
    pub hidden_findings: usize,
    /// The services it becomes.
    #[serde(default)]
    pub services: Vec<ComposeService>,
    /// Service names by level.
    #[serde(default)]
    pub deploy_order: Vec<Vec<String>>,
    /// The env files it names.
    #[serde(default)]
    pub env_files: Vec<ComposeEnvFile>,
}

/// Something the server says about a Compose file.
#[derive(Debug, Clone, Deserialize)]
pub struct ComposeFinding {
    /// `blocker`, `warning` or `note`.
    pub level: String,
    /// The service it is about.
    pub service: Option<String>,
    /// The line of the file.
    pub line: Option<usize>,
    /// The English text.
    pub message: String,
}

/// An env file a Compose file names.
#[derive(Debug, Clone, Deserialize)]
pub struct ComposeEnvFile {
    /// Its path, as in the file.
    pub path: String,
}

/// A service of a [`ComposePreview`].
#[derive(Debug, Clone, Deserialize)]
pub struct ComposeService {
    /// Name.
    pub name: String,
    /// Image.
    pub image: Option<String>,
    /// The port it listens on.
    pub port: Option<u16>,
    /// Domains.
    #[serde(default)]
    pub domains: Vec<String>,
    /// Services deployed before it.
    #[serde(default)]
    pub depends_on: Vec<String>,
    /// Its variables.
    #[serde(default)]
    pub variables: Vec<ComposeVariable>,
    /// Its volumes.
    #[serde(default)]
    pub volumes: Vec<Volume>,
}

/// A variable of a [`ComposeService`].
#[derive(Debug, Clone, Deserialize)]
pub struct ComposeVariable {
    /// Name.
    pub name: String,
    /// Whether it is stored as a sealed secret.
    pub secret: bool,
    /// Its value, unless it may be a credential.
    pub value: Option<String>,
}
