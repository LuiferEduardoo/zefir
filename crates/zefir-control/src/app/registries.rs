//! Private registry credentials: sealed at rest, write-only through the API,
//! handed to the agents with each deployment of an image of their registry
//! (see `docs/deployments.md#private-registries`).

use tracing::info;
use zefir_domain::{
    ImageRef, RegistryAuth, RegistryCredential, RegistryCredentialId, RegistryHost, SecretValue,
    validate_registry_password, validate_registry_username,
};

use super::{AppError, ControlPlane};

impl ControlPlane {
    /// Seals and stores the credential of a registry, replacing any previous
    /// one for the same host. It is used by the next deployment of an image
    /// of that registry.
    ///
    /// # Errors
    ///
    /// `Invalid` host, username or password.
    pub async fn set_registry_credential(
        &self,
        host: &str,
        username: &str,
        password: SecretValue,
    ) -> Result<RegistryCredential, AppError> {
        let host = RegistryHost::new(host)?;
        validate_registry_username(username)?;
        validate_registry_password(&password)?;
        let now = self.clock.now();
        let sealed = self.cipher.seal(
            &password,
            &RegistryCredential::associated_data(&host, username),
        )?;
        let credential = match self.repos.registries.get(&host).await? {
            Some(existing) => RegistryCredential {
                username: username.to_owned(),
                sealed,
                updated_at: now,
                ..existing
            },
            None => RegistryCredential {
                id: RegistryCredentialId::generate(),
                host,
                username: username.to_owned(),
                sealed,
                created_at: now,
                updated_at: now,
            },
        };
        self.repos.registries.upsert(&credential).await?;
        info!(registry = %credential.host, "registry credential set");
        Ok(credential)
    }

    /// Lists the registry credentials (sealed; the API never shows the
    /// password).
    ///
    /// # Errors
    ///
    /// A repository failure.
    pub async fn registry_credentials(&self) -> Result<Vec<RegistryCredential>, AppError> {
        Ok(self.repos.registries.list().await?)
    }

    /// Deletes the credential of a registry.
    ///
    /// # Errors
    ///
    /// `Invalid` host, `NotFound` when there is none.
    pub async fn delete_registry_credential(&self, host: &str) -> Result<(), AppError> {
        let host = RegistryHost::new(host)?;
        if !self.repos.registries.delete(&host).await? {
            return Err(AppError::NotFound(format!("registry credential `{host}`")));
        }
        info!(registry = %host, "registry credential deleted");
        Ok(())
    }

    /// The opened credential of the registry `image` is pulled from, if the
    /// Control Plane has one.
    ///
    /// # Errors
    ///
    /// `Internal` when the stored credential does not open (another master
    /// key, tampered row).
    pub(super) async fn registry_auth(
        &self,
        image: &ImageRef,
    ) -> Result<Option<RegistryAuth>, AppError> {
        // A locally built image is never pulled (plan 0009).
        if image.is_local_build() {
            return Ok(None);
        }
        let Some(host) = image.registry_host() else {
            return Ok(None);
        };
        let Some(credential) = self.repos.registries.get(&host).await? else {
            return Ok(None);
        };
        let password = self
            .cipher
            .open(
                &credential.sealed,
                &RegistryCredential::associated_data(&credential.host, &credential.username),
            )
            .map_err(|err| {
                AppError::Internal(format!(
                    "the credential of registry `{}` does not open: {err}",
                    credential.host
                ))
            })?;
        Ok(Some(RegistryAuth {
            host: credential.host,
            username: credential.username,
            password,
        }))
    }
}
