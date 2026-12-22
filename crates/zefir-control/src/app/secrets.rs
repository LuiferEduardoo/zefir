//! Secrets: sealed at rest, write-only through the API.

use std::collections::BTreeSet;

use tracing::{info, warn};
use zefir_domain::{EnvKey, NodeId, Secret, SecretId, SecretScope, SecretValue};

use super::placement::placed_or_none;
use super::{AppError, ControlPlane};

/// Who a secret belongs to, by name.
#[derive(Debug, Clone, Copy)]
pub enum SecretTarget<'a> {
    /// Shared by every service of the project.
    Project(&'a str),
    /// One service (overrides a project secret with the same key).
    Service(&'a str, &'a str),
}

impl ControlPlane {
    async fn scope(&self, target: SecretTarget<'_>) -> Result<SecretScope, AppError> {
        Ok(match target {
            SecretTarget::Project(project) => {
                SecretScope::Project(self.find_project(project).await?.id)
            }
            SecretTarget::Service(project, service) => {
                SecretScope::Service(self.find_service(project, service).await?.1.id)
            }
        })
    }

    /// Seals and stores a secret value (replacing any previous value). The value
    /// is used by the next deployment; remote nodes running an affected service
    /// get it in their desired state at once.
    ///
    /// # Errors
    ///
    /// `NotFound` target, `Invalid` key.
    pub async fn set_secret(
        &self,
        target: SecretTarget<'_>,
        key: &str,
        value: SecretValue,
    ) -> Result<Secret, AppError> {
        let scope = self.scope(target).await?;
        let key = EnvKey::new(key)?;
        let now = self.clock.now();
        let sealed = self.cipher.seal(&value, &scope.associated_data(&key))?;
        let secret = match self.repos.secrets.get(scope, &key).await? {
            Some(existing) => Secret {
                sealed,
                updated_at: now,
                ..existing
            },
            None => Secret {
                id: SecretId::generate(),
                scope,
                key,
                sealed,
                created_at: now,
                updated_at: now,
            },
        };
        self.repos.secrets.upsert(&secret).await?;
        info!(scope = %secret.scope, key = %secret.key, "secret set");
        self.push_secret_change(scope).await;
        Ok(secret)
    }

    /// Lists secrets (sealed; the API only ever shows their keys).
    ///
    /// # Errors
    ///
    /// `NotFound` target.
    pub async fn secrets(&self, target: SecretTarget<'_>) -> Result<Vec<Secret>, AppError> {
        let scope = self.scope(target).await?;
        Ok(self.repos.secrets.list(scope).await?)
    }

    /// Deletes a secret.
    ///
    /// # Errors
    ///
    /// `NotFound` target or key.
    pub async fn delete_secret(&self, target: SecretTarget<'_>, key: &str) -> Result<(), AppError> {
        let scope = self.scope(target).await?;
        let key = EnvKey::new(key)?;
        if !self.repos.secrets.delete(scope, &key).await? {
            return Err(AppError::NotFound(format!("secret `{key}`")));
        }
        info!(scope = %scope, key = %key, "secret deleted");
        self.push_secret_change(scope).await;
        Ok(())
    }

    /// Pushes the desired state of the remote nodes running a service the
    /// secret belongs to (every service of its project, for a project
    /// secret): a rotation does not move the services' revision, so the
    /// nodes would not see it otherwise. Best effort.
    async fn push_secret_change(&self, scope: SecretScope) {
        let affected = async {
            let services = match scope {
                SecretScope::Project(project) => {
                    self.repos.services.list_by_project(project).await?
                }
                SecretScope::Service(service) => self
                    .repos
                    .services
                    .get(service)
                    .await?
                    .into_iter()
                    .collect(),
            };
            let views = self.node_views().await?;
            Ok::<BTreeSet<NodeId>, AppError>(
                services
                    .iter()
                    .flat_map(|service| placed_or_none(service, &views))
                    .collect(),
            )
        }
        .await;
        match affected {
            Ok(nodes) => self.push_desired(nodes).await,
            Err(err) => warn!(scope = %scope, error = %err, "cannot push the secret change"),
        }
    }
}
