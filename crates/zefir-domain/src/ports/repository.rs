//! Persistence ports for the Control Plane's intent (projects, services, domains,
//! secrets) and history.

use async_trait::async_trait;
use thiserror::Error;

use crate::{
    DomainId, EnvKey, Hostname, Project, ProjectId, ProjectName, Secret, SecretScope, Service,
    ServiceDomain, ServiceId, ServiceName,
};

/// A persistence failure.
#[derive(Debug, Error)]
pub enum RepositoryError {
    /// The referenced record does not exist.
    #[error("{entity} `{id}` not found")]
    NotFound {
        /// Entity type (for example `"service"`).
        entity: &'static str,
        /// Identifier or name that was looked up.
        id: String,
    },
    /// A uniqueness or reference constraint was violated (duplicate name, unknown
    /// parent, ...).
    #[error("conflict: {0}")]
    Conflict(String),
    /// Stored data could not be mapped back to valid domain values.
    #[error("corrupt record: {0}")]
    Corrupt(String),
    /// The storage backend failed.
    #[error("storage backend error: {0}")]
    Backend(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Stores [`Project`]s.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ProjectRepository: Send + Sync {
    /// Inserts a new project.
    async fn insert(&self, project: &Project) -> Result<(), RepositoryError>;
    /// Updates an existing project.
    async fn update(&self, project: &Project) -> Result<(), RepositoryError>;
    /// Loads a project by id.
    async fn get(&self, id: ProjectId) -> Result<Option<Project>, RepositoryError>;
    /// Loads a project by name.
    async fn find_by_name(&self, name: &ProjectName) -> Result<Option<Project>, RepositoryError>;
    /// Lists every project, ordered by name.
    async fn list(&self) -> Result<Vec<Project>, RepositoryError>;
    /// Deletes a project and, in cascade, its services and their domains.
    async fn delete(&self, id: ProjectId) -> Result<(), RepositoryError>;
}

/// Stores [`Service`]s.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ServiceRepository: Send + Sync {
    /// Inserts a new service.
    async fn insert(&self, service: &Service) -> Result<(), RepositoryError>;
    /// Updates an existing service.
    async fn update(&self, service: &Service) -> Result<(), RepositoryError>;
    /// Loads a service by id.
    async fn get(&self, id: ServiceId) -> Result<Option<Service>, RepositoryError>;
    /// Loads a service by project and name.
    async fn find_by_name(
        &self,
        project: ProjectId,
        name: &ServiceName,
    ) -> Result<Option<Service>, RepositoryError>;
    /// Lists the services of a project, ordered by name.
    async fn list_by_project(&self, project: ProjectId) -> Result<Vec<Service>, RepositoryError>;
    /// Deletes a service and, in cascade, its domains.
    async fn delete(&self, id: ServiceId) -> Result<(), RepositoryError>;
}

/// Stores [`ServiceDomain`]s. Hostnames are unique across the Control Plane.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait DomainRepository: Send + Sync {
    /// Attaches a hostname to a service.
    async fn insert(&self, domain: &ServiceDomain) -> Result<(), RepositoryError>;
    /// Lists the domains of a service, ordered by hostname.
    async fn list_by_service(
        &self,
        service: ServiceId,
    ) -> Result<Vec<ServiceDomain>, RepositoryError>;
    /// Finds the domain record for a hostname.
    async fn find_by_hostname(
        &self,
        hostname: &Hostname,
    ) -> Result<Option<ServiceDomain>, RepositoryError>;
    /// Detaches a hostname.
    async fn delete(&self, id: DomainId) -> Result<(), RepositoryError>;
}

/// Stores encrypted [`Secret`]s. Keys are unique per scope.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait SecretRepository: Send + Sync {
    /// Inserts a secret, or replaces the sealed value of the secret with the same
    /// scope and key (keeping its id and creation time).
    async fn upsert(&self, secret: &Secret) -> Result<(), RepositoryError>;
    /// Loads one secret.
    async fn get(
        &self,
        scope: SecretScope,
        key: &EnvKey,
    ) -> Result<Option<Secret>, RepositoryError>;
    /// Lists the secrets of a scope, ordered by key.
    async fn list(&self, scope: SecretScope) -> Result<Vec<Secret>, RepositoryError>;
    /// Deletes a secret; returns `false` if it did not exist.
    async fn delete(&self, scope: SecretScope, key: &EnvKey) -> Result<bool, RepositoryError>;
}
