//! Container specs for service, candidate and migration containers.
//!
//! # Network isolation
//!
//! - Every service container joins its project network (`zefir-p-<project>`), where
//!   siblings reach it by its service name (a DNS alias).
//! - Only [`Exposure::Public`] services also join the edge network (`zefir-edge`),
//!   where Caddy reaches them by container name.
//! - [`Exposure::Internal`] services (databases, caches, workers) never join the edge
//!   network and get no proxy route.
//! - No service container ever publishes a host port.
//!
//! # Volumes
//!
//! Service and migration containers mount the service's volumes (named volumes
//! and bind mounts, see [`zefir_domain::Volume`]). Containers are only created by
//! deployments, so a change to the volumes takes effect at the next deployment;
//! during a blue-green deployment the live and candidate containers mount them
//! at the same time.
//!
//! [`Exposure::Public`]: zefir_domain::Exposure::Public
//! [`Exposure::Internal`]: zefir_domain::Exposure::Internal

use zefir_domain::naming::{ResourceNaming, labels};
use zefir_domain::ports::{ContainerSpec, Labels, NetworkAttachment, RestartPolicy, SecretCipher};
use zefir_domain::{DeploymentId, ImageRef, ReleaseId};

use crate::{AgentError, ServiceDefinition};

/// What a container is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContainerRole {
    /// A long-running service container (live or candidate).
    Service,
    /// An ephemeral migration container.
    Migration,
}

/// The networks a service container joins, primary first.
pub(crate) fn attachments(
    naming: &ResourceNaming,
    def: &ServiceDefinition,
) -> Vec<NetworkAttachment> {
    let mut networks = vec![NetworkAttachment {
        network: naming.project_network(&def.project.name),
        aliases: vec![def.service.name.to_string()],
    }];
    if def.service.exposure.is_public() {
        networks.push(NetworkAttachment {
            network: naming.edge_network(),
            aliases: vec![],
        });
    }
    networks
}

/// Identity of a container to create for a deployment.
#[derive(Debug, Clone)]
pub(crate) struct ContainerPlan<'a> {
    /// Container name.
    pub name: &'a str,
    /// Image to run.
    pub image: &'a ImageRef,
    /// What the container is for.
    pub role: ContainerRole,
    /// The deployment creating it.
    pub deployment: DeploymentId,
    /// The release it runs.
    pub release: ReleaseId,
}

/// Builds the spec of a container for `def`.
///
/// Secrets are decrypted here, at the last possible moment; the plaintext only
/// lives in the returned spec (whose `Debug` output prints variable names only).
///
/// # Errors
///
/// Returns [`AgentError::Secret`] if a secret does not authenticate and
/// [`AgentError::SecretEncoding`] if it is not UTF-8.
pub(crate) fn container_spec(
    naming: &ResourceNaming,
    cipher: &dyn SecretCipher,
    def: &ServiceDefinition,
    plan: &ContainerPlan<'_>,
) -> Result<ContainerSpec, AgentError> {
    let mut env = def.service.env.clone();
    for (key, secret) in &def.secrets {
        let value = cipher
            .open(&secret.sealed, &secret.scope.associated_data(key))
            .map_err(|source| AgentError::Secret {
                key: key.clone(),
                source,
            })?;
        let value = std::str::from_utf8(value.expose())
            .map_err(|_| AgentError::SecretEncoding(key.clone()))?;
        env.insert(key.clone(), value);
    }

    let (role_label, cmd, restart_policy) = match plan.role {
        ContainerRole::Service => (
            labels::ROLE_SERVICE,
            def.service.command.clone(),
            RestartPolicy::UnlessStopped,
        ),
        ContainerRole::Migration => (
            labels::ROLE_MIGRATION,
            def.service.migrate_cmd.clone(),
            RestartPolicy::No,
        ),
    };
    Ok(ContainerSpec {
        name: plan.name.to_owned(),
        image: plan.image.clone(),
        cmd,
        env,
        labels: Labels::from([
            (labels::PROJECT.to_owned(), def.project.name.to_string()),
            (labels::SERVICE.to_owned(), def.service.name.to_string()),
            (labels::SERVICE_ID.to_owned(), def.service.id.to_string()),
            (labels::TIER.to_owned(), def.service.tier.to_string()),
            (labels::RELEASE.to_owned(), plan.release.to_string()),
            (labels::DEPLOYMENT.to_owned(), plan.deployment.to_string()),
            (labels::ROLE.to_owned(), role_label.to_owned()),
        ]),
        networks: attachments(naming, def),
        published_ports: Vec::new(),
        mounts: Vec::new(),
        // Migration containers get the volumes too: a migration often has to
        // reach the data it migrates.
        volumes: def.service.volumes.clone(),
        restart_policy,
        stop_grace: def.service.stop_grace,
        memory_limit_bytes: None,
    })
}
