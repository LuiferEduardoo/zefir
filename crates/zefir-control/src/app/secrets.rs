//! Secrets: sealed at rest, write-only through the API.

use tracing::info;
use zefir_domain::{EnvKey, Secret, SecretId, SecretScope, SecretValue};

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
    /// is used by the next deployment.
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
        Ok(())
    }
}
