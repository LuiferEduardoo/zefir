//! The Control Plane's use cases. HTTP handlers are thin wrappers around these.

mod accounts;
mod audit;
mod auth;
mod backups;
mod builds;
mod catalog;
mod compose;
mod deploys;
mod enroll;
mod fleet;
mod github;
mod logs;
mod monitoring;
mod nodes;
mod placement;
mod registries;
mod secrets;
mod shedding;
mod stack;
mod templates;
mod updates;

use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use thiserror::Error;
use tokio::sync::{OnceCell, Semaphore};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use tracing::error;
use zefir_agent::monitor::WorkloadSource;
use zefir_agent::{AgentError, ServiceDefinition};
use zefir_domain::ports::{
    ApiTokenRepository, AuditRepository, CipherError, Clock, DeploymentRepository,
    DomainRepository, NodeRepository, PasswordHasher, ProjectRepository,
    RegistryCredentialRepository, ReleaseRepository, RepositoryError, SecretCipher,
    SecretRepository, ServiceRepository, SessionRepository, UserRepository, WebhookRepository,
};
use zefir_domain::{
    Hostname, LoginThrottle, NodeView, Project, ProjectName, Release, SecretScope, Service,
    ServiceName, ValidationError,
};
use zeroize::Zeroizing;

use crate::fleet::{AgentDirectory, DirectoryEntry, FleetServer, NoDefaultNode};
use crate::monitoring::MonitoringHub;
use crate::webhook::WebhookError;

pub use accounts::{ClientInfo, SessionGrant, SetupTokenSink};
pub use audit::{AuditEvent, anonymous};
pub use auth::{Credentials, NewToken, Principal};
pub use backups::{
    BACKUP_TICK, BackupView, DestinationInput, MAX_BACKUPS_LISTED, PolicyInput, RestoreInput,
};
pub use builds::BuildLog;
pub use catalog::{
    DisplayNameInput, GitSourceInput, PlacementInput, ProbeInput, ProjectInput, ProjectUpdate,
    ServiceInput, SourceInput, VolumeInput,
};
pub use compose::{ComposeImport, ComposeInput, ComposePreview, ComposeServiceInput, Sensitive};
pub use deploys::{DeployTargets, NODE_OFFLINE, NodeDeployment, Rollout};
pub use enroll::{CreatedEnrollToken, EnrollmentPorts, NewEnrollToken};
pub use fleet::LocalAgent;
pub use github::{
    AppView, BuildOptions, BuildPorts, GITHUB_WEB, GithubHook, HookOutcome, MAX_HOOK_BYTES,
    ManifestStart,
};
pub use logs::{
    DEFAULT_LOG_TAIL, LogsInput, MAX_LOG_LINE_BYTES, MAX_LOG_STREAMS, MAX_LOG_TAIL, NodeLogLine,
    ServiceLogs,
};
pub use monitoring::RangeInput;
pub use nodes::{InstanceState, NodeDetail, NodeInfo, ServiceInstance};
pub use secrets::SecretTarget;
pub use shedding::{RecoveryInput, ShedPolicyInput, TriggerInput};
pub use templates::{GeneratedSecret, InstantiateInput, Instantiation};
pub use updates::{
    AgentUpdate, AgentUpdateState, ApplyOutcome, UPDATE_TICK, UpdateFiles, UpdatePorts,
    UpdateSettingsInput, UpdateView, WindowInput,
};

/// A use case failure, mapped to an HTTP status by the API layer.
#[derive(Debug, Error)]
pub enum AppError {
    /// The request is malformed or violates a domain rule (`400`).
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    /// The request leaves out a choice the Control Plane cannot make for it,
    /// such as which node to ask (`400`). The message is returned.
    #[error("{0}")]
    BadRequest(String),
    /// Missing or invalid credentials or signature (`401`). The reason is logged,
    /// never returned.
    #[error("unauthorized")]
    Unauthorized(String),
    /// Too many failed logins: retry after this delay (`429` with `Retry-After`).
    #[error("too many failed attempts, retry later")]
    TooManyRequests(Duration),
    /// Authenticated, but not allowed: a missing scope or a failed CSRF check
    /// (`403`). The message is returned.
    #[error("{0}")]
    Forbidden(String),
    /// The target does not exist (`404`).
    #[error("{0} not found")]
    NotFound(String),
    /// The request conflicts with current state (`409`).
    #[error("{0}")]
    Conflict(String),
    /// No agent is attached to execute the request (`503`).
    #[error("{0}")]
    Unavailable(String),
    /// An external service (a notification channel) failed (`502`).
    #[error("{0}")]
    Upstream(String),
    /// Anything else (`500`). Details are logged, never returned.
    #[error("internal error")]
    Internal(String),
}

impl From<RepositoryError> for AppError {
    fn from(err: RepositoryError) -> Self {
        match err {
            RepositoryError::NotFound { entity, id } => Self::NotFound(format!("{entity} `{id}`")),
            RepositoryError::Conflict(message) => Self::Conflict(message),
            other => Self::Internal(other.to_string()),
        }
    }
}

impl From<CipherError> for AppError {
    fn from(err: CipherError) -> Self {
        Self::Internal(err.to_string())
    }
}

impl From<WebhookError> for AppError {
    fn from(err: WebhookError) -> Self {
        Self::Unauthorized(format!("webhook rejected: {err}"))
    }
}

impl From<AgentError> for AppError {
    fn from(err: AgentError) -> Self {
        match err {
            AgentError::Invalid(invalid) => Self::Invalid(invalid),
            AgentError::NotDeployed(service) => {
                Self::Conflict(format!("service `{service}` has not been deployed yet"))
            }
            AgentError::Unavailable(message) | AgentError::Offline(message) => {
                Self::Unavailable(message)
            }
            other => Self::Internal(other.to_string()),
        }
    }
}

/// The persistence ports used by the Control Plane.
#[derive(Clone)]
pub struct Repositories {
    /// Projects.
    pub projects: Arc<dyn ProjectRepository>,
    /// Services.
    pub services: Arc<dyn ServiceRepository>,
    /// Service domains.
    pub domains: Arc<dyn DomainRepository>,
    /// Sealed secrets.
    pub secrets: Arc<dyn SecretRepository>,
    /// Releases.
    pub releases: Arc<dyn ReleaseRepository>,
    /// Deployments and their events.
    pub deployments: Arc<dyn DeploymentRepository>,
    /// API tokens.
    pub tokens: Arc<dyn ApiTokenRepository>,
    /// Webhook secrets and nonces.
    pub webhooks: Arc<dyn WebhookRepository>,
    /// Dashboard users.
    pub users: Arc<dyn UserRepository>,
    /// Browser sessions.
    pub sessions: Arc<dyn SessionRepository>,
    /// The audit log.
    pub audit: Arc<dyn AuditRepository>,
    /// The fleet's nodes.
    pub nodes: Arc<dyn NodeRepository>,
    /// Private registry credentials (sealed).
    pub registries: Arc<dyn RegistryCredentialRepository>,
}

/// Tunables of the Control Plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlOptions {
    /// Deployed releases kept per service as rollback targets.
    pub retained_releases: usize,
    /// Dashboard sessions.
    pub auth: AuthOptions,
    /// The host the dashboard is published on (`[dashboard] publish`): no
    /// service may use it as a domain.
    pub dashboard_host: Option<Hostname>,
}

impl Default for ControlOptions {
    fn default() -> Self {
        Self {
            retained_releases: Release::DEFAULT_RETAINED,
            auth: AuthOptions::default(),
            dashboard_host: None,
        }
    }
}

/// Dashboard session settings (`[auth]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthOptions {
    /// A session expires after this long without a request.
    pub session_idle: Duration,
    /// A session expires this long after login, whatever its activity.
    pub session_ttl: Duration,
    /// Mark the session cookie `Secure` (and use the `__Host-` cookie prefix).
    pub cookie_secure: bool,
    /// The public origin of the dashboard (`https://zefir.example.com`), checked
    /// against the `Origin` of cookie-authenticated requests. Without it, the
    /// `Origin` must match the request's `Host`.
    pub public_origin: Option<String>,
}

impl Default for AuthOptions {
    fn default() -> Self {
        Self {
            session_idle: Duration::from_hours(8),
            session_ttl: Duration::from_hours(7 * 24),
            cookie_secure: true,
            public_origin: None,
        }
    }
}

/// Password hashes computed at once (Argon2id uses ~19 MiB each), so a burst of
/// logins cannot exhaust memory.
const PASSWORD_SLOTS: usize = 4;

/// The Control Plane application: intent, history, credentials and the deploy
/// queue.
pub struct ControlPlane {
    repos: Repositories,
    cipher: Arc<dyn SecretCipher>,
    hasher: Arc<dyn PasswordHasher>,
    clock: Arc<dyn Clock>,
    /// The nodes deploys and service operations are sent to.
    fleet: Arc<AgentDirectory>,
    /// The fleet server remote nodes connect to, once attached
    /// ([`Self::attach_remote_nodes`]): newly enrolled nodes join
    /// [`Self::fleet`] through it, revoked ones are disconnected.
    remote: OnceLock<Arc<FleetServer>>,
    /// Node enrollment (`[grpc]`), if enabled.
    enrollment: Option<EnrollmentPorts>,
    options: ControlOptions,
    monitoring: Option<Arc<MonitoringHub>>,
    tasks: Mutex<JoinSet<()>>,
    /// Failed logins per username and client address, and failed node
    /// enrollments per client address (in memory).
    throttle: Mutex<LoginThrottle>,
    /// The first-run setup token, while no user exists.
    setup_token: Mutex<Option<Zeroizing<String>>>,
    /// Where the setup token is handed to the operator, if anywhere.
    setup_sink: Option<Arc<dyn SetupTokenSink>>,
    /// Serializes first-run setups.
    setup_lock: tokio::sync::Mutex<()>,
    /// Serializes role changes and user deletions, so that concurrent ones
    /// cannot together remove every administrator.
    roles_lock: tokio::sync::Mutex<()>,
    /// Serializes desired-state pushes, so each node gets them in order.
    desired_push: tokio::sync::Mutex<()>,
    /// A hash verified when a login names an unknown user, so the response time
    /// does not reveal which usernames exist.
    dummy_hash: OnceCell<String>,
    /// Bounds concurrent password hashing.
    password_slots: Semaphore,
    /// Bounds concurrent log streams ([`MAX_LOG_STREAMS`]).
    log_slots: Arc<Semaphore>,
    /// Cancelled when the server shuts down: ends live streams.
    shutdown: CancellationToken,
    /// The self-update, if enabled ([`Self::with_updates`]).
    updates: Option<updates::Updates>,
    /// GitHub sources and builds, if enabled ([`Self::with_builds`]).
    builds: Option<builds::Builds>,
    /// Database backups, if enabled ([`Self::with_backups`]).
    backups: Option<backups::Backups>,
}

impl std::fmt::Debug for ControlPlane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlPlane")
            .field("nodes", &self.fleet.len())
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl ControlPlane {
    /// Wires the Control Plane with no node attached: until
    /// [`Self::start_fleet`] attaches the local node (or remote nodes are
    /// added to [`Self::fleet`]), every operation that needs one (deploys,
    /// start/stop/restart) answers `503`.
    #[must_use]
    pub fn new(
        repos: Repositories,
        cipher: Arc<dyn SecretCipher>,
        hasher: Arc<dyn PasswordHasher>,
        clock: Arc<dyn Clock>,
        options: ControlOptions,
    ) -> Self {
        Self {
            repos,
            cipher,
            hasher,
            clock,
            fleet: Arc::new(AgentDirectory::new()),
            remote: OnceLock::new(),
            enrollment: None,
            options,
            monitoring: None,
            tasks: Mutex::new(JoinSet::new()),
            throttle: Mutex::new(LoginThrottle::new()),
            setup_token: Mutex::new(None),
            setup_sink: None,
            setup_lock: tokio::sync::Mutex::new(()),
            roles_lock: tokio::sync::Mutex::new(()),
            desired_push: tokio::sync::Mutex::new(()),
            dummy_hash: OnceCell::new(),
            password_slots: Semaphore::new(PASSWORD_SLOTS),
            log_slots: Arc::new(Semaphore::new(MAX_LOG_STREAMS)),
            shutdown: CancellationToken::new(),
            updates: None,
            builds: None,
            backups: None,
        }
    }

    /// Hands the first-run setup token to the operator through `sink`
    /// (published when issued, cleared once a user exists; see
    /// [`Self::issue_setup_token`]).
    #[must_use]
    pub fn with_setup_token_sink(mut self, sink: Arc<dyn SetupTokenSink>) -> Self {
        self.setup_sink = Some(sink);
        self
    }

    /// Ends live streams (logs) when `shutdown` is cancelled, so a graceful
    /// shutdown does not wait for clients following them.
    #[must_use]
    pub fn with_shutdown(mut self, shutdown: CancellationToken) -> Self {
        self.shutdown = shutdown;
        self
    }

    /// The dashboard session settings.
    #[must_use]
    pub fn auth_options(&self) -> &AuthOptions {
        &self.options.auth
    }

    /// Routes deploy failures to alerts and serves the monitoring API through
    /// `hub` (without it, monitoring endpoints answer `503`).
    #[must_use]
    pub fn with_monitoring(mut self, hub: Arc<MonitoringHub>) -> Self {
        self.monitoring = Some(hub);
        self
    }

    fn hub(&self) -> Result<&Arc<MonitoringHub>, AppError> {
        self.monitoring
            .as_ref()
            .ok_or_else(|| AppError::Unavailable("monitoring is not enabled".to_owned()))
    }

    /// The node that node-level operations without a node (host metrics,
    /// health, shedding) are sent to ([`AgentDirectory::default_node`]).
    /// Service operations go to the service's placement instead
    /// ([`Self::select_nodes`]).
    fn target(&self) -> Result<DirectoryEntry, AppError> {
        self.fleet.default_node().map_err(|err| match err {
            NoDefaultNode::Empty => AppError::Unavailable(
                "no agent is attached to this Control Plane (start it with --with-agent)"
                    .to_owned(),
            ),
            NoDefaultNode::Ambiguous(_) => AppError::BadRequest(format!("{err}: specify a node")),
        })
    }

    /// Runs `task` in the background, tracked so [`Self::shutdown`] can wait for it.
    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = self
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while tasks.try_join_next().is_some() {}
        tasks.spawn(task);
    }

    /// Waits for every background task (running deployments) to finish.
    pub async fn shutdown(&self) {
        let mut tasks = std::mem::take(
            &mut *self
                .tasks
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        while let Some(result) = tasks.join_next().await {
            if let Err(err) = result {
                error!(error = %err, "background task panicked");
            }
        }
    }

    async fn find_project(&self, name: &str) -> Result<Project, AppError> {
        let name = ProjectName::new(name)?;
        self.repos
            .projects
            .find_by_name(&name)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("project `{name}`")))
    }

    async fn find_service(
        &self,
        project: &str,
        name: &str,
    ) -> Result<(Project, Service), AppError> {
        let project = self.find_project(project).await?;
        let name = ServiceName::new(name)?;
        let service = self
            .repos
            .services
            .find_by_name(project.id, &name)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("service `{}/{name}`", project.name)))?;
        Ok((project, service))
    }

    /// Everything the agent needs to run a service: domains and its sealed
    /// secrets (resolved, still encrypted).
    async fn definition(
        &self,
        project: Project,
        service: Service,
    ) -> Result<ServiceDefinition, AppError> {
        Ok(definition(&self.repos, project, service).await?)
    }
}

/// Builds the definition of a service from the repositories.
pub(crate) async fn definition(
    repos: &Repositories,
    project: Project,
    service: Service,
) -> Result<ServiceDefinition, RepositoryError> {
    let domains = repos.domains.list_by_service(service.id).await?;
    let mut secrets = repos.secrets.list(SecretScope::Project(project.id)).await?;
    secrets.extend(repos.secrets.list(SecretScope::Service(service.id)).await?);
    let mut def = ServiceDefinition::new(project, service).with_secrets(secrets);
    def.domains = domains;
    Ok(def)
}

/// The services placed on the local node, as the embedded agent's
/// [`WorkloadSource`] (in all-in-one mode with a single node, every service).
///
/// Before the local node's `nodes` row exists (startup), services without a
/// placement are listed: they default to the local node.
#[derive(Clone)]
pub struct RepositoryWorkloads {
    repos: Repositories,
}

impl RepositoryWorkloads {
    /// Reads services from `repos`.
    #[must_use]
    pub fn new(repos: Repositories) -> Self {
        Self { repos }
    }
}

#[async_trait::async_trait]
impl WorkloadSource for RepositoryWorkloads {
    async fn services(&self) -> Result<Vec<ServiceDefinition>, AgentError> {
        let views: Vec<NodeView> = self
            .repos
            .nodes
            .list()
            .await?
            .iter()
            .map(NodeView::from)
            .collect();
        let local = views.iter().find(|view| view.local).map(|view| view.id);
        let mut definitions = Vec::new();
        for project in self.repos.projects.list().await? {
            for service in self.repos.services.list_by_project(project.id).await? {
                let here = match local {
                    Some(local) => placement::placed_or_none(&service, &views).contains(&local),
                    None => service.placement.is_none(),
                };
                if here {
                    definitions.push(definition(&self.repos, project.clone(), service).await?);
                }
            }
        }
        Ok(definitions)
    }
}
