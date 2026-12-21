//! What the agent needs to know to run one service.

use std::collections::BTreeMap;

use zefir_domain::{
    DesiredState, EnvKey, Project, Secret, SecretScope, Service, ServiceDomain, ValidationError,
};

/// Everything the agent needs to run one service.
///
/// Secrets travel **sealed**: they are only decrypted while the container
/// environment is built (see [`crate::spec`]), right before a container is created.
#[derive(Debug, Clone)]
pub struct ServiceDefinition {
    /// The owning project.
    pub project: Project,
    /// The service.
    pub service: Service,
    /// Hostnames routed to the service (public services only).
    pub domains: Vec<ServiceDomain>,
    /// The sealed secret for every key the service references, already resolved
    /// (a service-scoped secret overrides a project-scoped one with the same key).
    pub secrets: BTreeMap<EnvKey, Secret>,
}

impl ServiceDefinition {
    /// A definition without domains or secrets.
    #[must_use]
    pub fn new(project: Project, service: Service) -> Self {
        Self {
            project,
            service,
            domains: Vec::new(),
            secrets: BTreeMap::new(),
        }
    }

    /// Resolves the referenced secrets from the project's and the service's sealed
    /// secrets: service-scoped values win. Unreferenced secrets are dropped.
    #[must_use]
    pub fn with_secrets(mut self, available: impl IntoIterator<Item = Secret>) -> Self {
        let mut resolved = BTreeMap::new();
        for secret in available {
            let referenced = self.service.secrets.iter().any(|r| r.key == secret.key);
            let in_scope = match secret.scope {
                SecretScope::Project(id) => id == self.project.id,
                SecretScope::Service(id) => id == self.service.id,
            };
            if !referenced || !in_scope {
                continue;
            }
            let overrides = matches!(secret.scope, SecretScope::Service(_));
            if overrides || !resolved.contains_key(&secret.key) {
                resolved.insert(secret.key.clone(), secret);
            }
        }
        self.secrets = resolved;
        self
    }

    /// Checks the definition is consistent.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if the service is invalid, belongs to another
    /// project, has domains while internal, or references a secret that has no
    /// value (or a value from another project or service).
    pub fn validate(&self) -> Result<(), ValidationError> {
        self.service.validate()?;
        if self.service.project_id != self.project.id {
            return Err(ValidationError::new(
                "service",
                self.service.name.as_str(),
                "belongs to another project",
            ));
        }
        self.service.validate_domains(&self.domains)?;
        for reference in &self.service.secrets {
            let valid = self.secrets.get(&reference.key).is_some_and(|secret| {
                secret.key == reference.key
                    && match secret.scope {
                        SecretScope::Project(id) => id == self.project.id,
                        SecretScope::Service(id) => id == self.service.id,
                    }
            });
            if !valid {
                return Err(ValidationError::new(
                    "secret",
                    reference.key.as_str(),
                    "referenced by the service but not set for it or its project",
                ));
            }
        }
        Ok(())
    }

    /// `true` when the operator wants the service running and shedding has not
    /// stopped it.
    #[must_use]
    pub fn should_run(&self) -> bool {
        self.service.desired_state == DesiredState::Running && !self.service.shed
    }
}
