//! The Control Plane's use cases. HTTP handlers are thin wrappers around these.

mod auth;
mod catalog;
mod deploys;
mod monitoring;
mod secrets;
mod shedding;

use std::sync::{Arc, Mutex};

use thiserror::Error;
use tokio::task::JoinSet;
use tracing::error;
use zefir_agent::monitor::WorkloadSource;
use zefir_agent::{AgentError, ServiceDefinition};
use zefir_domain::ports::{
    ApiTokenRepository, CipherError, Clock, DeploymentRepository, DomainRepository,
    ProjectRepository, ReleaseRepository, RepositoryError, SecretCipher, SecretRepository,
    ServiceRepository, WebhookRepository,
};
use zefir_domain::{
    Project, ProjectName, Release, SecretScope, Service, ServiceName, ValidationError,
};

use crate::agent::NodeAgent;
use crate::monitoring::MonitoringHub;
use crate::webhook::WebhookError;

pub use auth::{NewToken, Principal};
pub use catalog::{ProbeInput, ProjectInput, ServiceInput};
pub use monitoring::RangeInput;
pub use secrets::SecretTarget;
pub use shedding::{RecoveryInput, ShedPolicyInput, TriggerInput};

/// A use case failure, mapped to an HTTP status by the API layer.
#[derive(Debug, Error)]
pub enum AppError {
    /// The request is malformed or violates a domain rule (`400`).
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    /// Missing or invalid credentials or signature (`401`). The reason is logged,
    /// never returned.
    #[error("unauthorized")]
    Unauthorized(String),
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
            AgentError::Unavailable(message) => Self::Unavailable(message),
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
}

/// Tunables of the Control Plane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlOptions {
    /// Deployed releases kept per service as rollback targets.
    pub retained_releases: usize,
}

impl Default for ControlOptions {
    fn default() -> Self {
        Self {
            retained_releases: Release::DEFAULT_RETAINED,
        }
    }
}

/// The Control Plane application: intent, history, credentials and the deploy
/// queue.
pub struct ControlPlane {
    repos: Repositories,
    cipher: Arc<dyn SecretCipher>,
    clock: Arc<dyn Clock>,
    agent: Option<Arc<dyn NodeAgent>>,
    options: ControlOptions,
    monitoring: Option<Arc<MonitoringHub>>,
    tasks: Mutex<JoinSet<()>>,
}

impl std::fmt::Debug for ControlPlane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlPlane")
            .field("agent", &self.agent.is_some())
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl ControlPlane {
    /// Wires the Control Plane. Without an agent, every operation that needs one
    /// (deploys, start/stop/restart) answers `503`.
    #[must_use]
    pub fn new(
        repos: Repositories,
        cipher: Arc<dyn SecretCipher>,
        clock: Arc<dyn Clock>,
        agent: Option<Arc<dyn NodeAgent>>,
        options: ControlOptions,
    ) -> Self {
        Self {
            repos,
            cipher,
            clock,
            agent,
            options,
            monitoring: None,
            tasks: Mutex::new(JoinSet::new()),
        }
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

    fn agent(&self) -> Result<Arc<dyn NodeAgent>, AppError> {
        self.agent.clone().ok_or_else(|| {
            AppError::Unavailable(
                "no agent is attached to this Control Plane (start it with --with-agent)"
                    .to_owned(),
            )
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

/// The services of this Control Plane, as the embedded agent's
/// [`WorkloadSource`]: in all-in-one mode every service runs on the local node.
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
        let mut definitions = Vec::new();
        for project in self.repos.projects.list().await? {
            for service in self.repos.services.list_by_project(project.id).await? {
                definitions.push(definition(&self.repos, project.clone(), service).await?);
            }
        }
        Ok(definitions)
    }
}
