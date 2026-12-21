//! Service lifecycle use cases: create, start, stop, restart and remove a service on
//! this node by wiring the [`ContainerRuntime`] and the [`ProxyGateway`].
//!
//! # Network isolation
//!
//! - Every service joins its project network (`zefir-p-<project>`), where siblings
//!   reach it by its service name (a DNS alias).
//! - Only [`Exposure::Public`] services also join the edge network (`zefir-edge`),
//!   where Caddy reaches them by container name.
//! - [`Exposure::Internal`] services (databases, caches, workers) never join the edge
//!   network and get no proxy route.
//! - No service container ever publishes a host port.

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::sync::Arc;

use thiserror::Error;
use zefir_domain::naming::{ResourceNaming, labels};
use zefir_domain::ports::{
    ContainerId, ContainerInfo, ContainerRuntime, ContainerSpec, Labels, NetworkAttachment,
    NetworkSpec, ProxyError, ProxyGateway, ProxyRoute, RestartPolicy, RouteId, RouteTarget,
    RuntimeError, Upstream,
};
use zefir_domain::{
    DesiredState, EnvKey, Exposure, Project, SecretValue, Service, ServiceDomain, ValidationError,
};

/// When to pull a service image before creating its container.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PullPolicy {
    /// Always pull (picks up moved tags such as `latest`).
    Always,
    /// Pull only if the image is not present locally.
    #[default]
    IfMissing,
    /// Never pull; fail if the image is missing.
    Never,
}

/// Everything the agent needs to run one service.
#[derive(Debug, Clone)]
pub struct ServiceDefinition {
    /// The owning project.
    pub project: Project,
    /// The service.
    pub service: Service,
    /// Hostnames routed to the service (public services only).
    pub domains: Vec<ServiceDomain>,
    /// Decrypted values of every secret the service references. Decryption is the
    /// caller's job; values are only used to build the container environment.
    pub secrets: BTreeMap<EnvKey, SecretValue>,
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

    /// Checks the definition is consistent.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if the service is invalid, belongs to another
    /// project, has domains while internal, or references a secret without a value.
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
        if let Some(missing) = self
            .service
            .secrets
            .iter()
            .find(|s| !self.secrets.contains_key(&s.key))
        {
            return Err(ValidationError::new(
                "secret",
                missing.key.as_str(),
                "referenced by the service but no value was provided",
            ));
        }
        Ok(())
    }

    fn should_run(&self) -> bool {
        self.service.desired_state == DesiredState::Running && !self.service.shed
    }
}

/// A service use case failure.
#[derive(Debug, Error)]
pub enum AgentError {
    /// The service definition is invalid.
    #[error(transparent)]
    Invalid(#[from] ValidationError),
    /// The container runtime failed.
    #[error(transparent)]
    Runtime(#[from] RuntimeError),
    /// The proxy failed.
    #[error(transparent)]
    Proxy(#[from] ProxyError),
    /// A secret value is not valid UTF-8 and cannot be passed as an environment
    /// variable.
    #[error("secret `{0}` is not valid UTF-8")]
    SecretEncoding(EnvKey),
}

/// Runs services on this node.
#[derive(Clone)]
pub struct ServiceManager {
    runtime: Arc<dyn ContainerRuntime>,
    proxy: Arc<dyn ProxyGateway>,
    naming: ResourceNaming,
    pull_policy: PullPolicy,
}

impl std::fmt::Debug for ServiceManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceManager")
            .field("naming", &self.naming)
            .field("pull_policy", &self.pull_policy)
            .finish_non_exhaustive()
    }
}

impl ServiceManager {
    /// Wires a manager from its ports.
    #[must_use]
    pub fn new(
        runtime: Arc<dyn ContainerRuntime>,
        proxy: Arc<dyn ProxyGateway>,
        naming: ResourceNaming,
    ) -> Self {
        Self {
            runtime,
            proxy,
            naming,
            pull_policy: PullPolicy::default(),
        }
    }

    /// Sets the image pull policy.
    #[must_use]
    pub fn with_pull_policy(mut self, policy: PullPolicy) -> Self {
        self.pull_policy = policy;
        self
    }

    /// The naming scheme in use.
    #[must_use]
    pub fn naming(&self) -> &ResourceNaming {
        &self.naming
    }

    /// The container name of a service.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if the name would not be a valid DNS label.
    pub fn container_name(&self, def: &ServiceDefinition) -> Result<String, ValidationError> {
        self.naming
            .container_name(&def.project.name, &def.service.name, None)
    }

    fn route_id(&self, def: &ServiceDefinition) -> Result<RouteId, ValidationError> {
        self.naming.route_id(&def.project.name, &def.service.name)
    }

    /// Creates (or recreates) the service container and wires networking and routing.
    ///
    /// Steps: ensure the project network (and the edge network for public
    /// services), make the image available, replace any existing container, create
    /// the new one, start it unless the service is stopped or shed, and publish the
    /// proxy route (503 maintenance when not running).
    ///
    /// Recreating an existing container causes a short interruption; zero-downtime
    /// replacement is the job of blue-green deploys.
    ///
    /// # Errors
    ///
    /// Returns an [`AgentError`] if validation or any port call fails.
    pub async fn create_service(&self, def: &ServiceDefinition) -> Result<ContainerId, AgentError> {
        def.validate()?;
        let name = self.container_name(def)?;
        self.ensure_networks(def).await?;
        self.ensure_image(def).await?;

        if self.runtime.inspect_container(&name).await?.is_some() {
            self.runtime
                .stop_container(&name, def.service.stop_grace)
                .await?;
            self.runtime.remove_container(&name, true).await?;
        }
        let id = self
            .runtime
            .create_container(&self.container_spec(def, &name)?)
            .await?;
        if def.should_run() {
            self.runtime.start_container(&name).await?;
        }
        self.sync_route(def, def.should_run()).await?;
        Ok(id)
    }

    /// Starts the service container (creating it if missing) and routes traffic to it.
    ///
    /// # Errors
    ///
    /// Returns an [`AgentError`] if validation or any port call fails.
    pub async fn start_service(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
        def.validate()?;
        let name = self.container_name(def)?;
        if self.runtime.inspect_container(&name).await?.is_none() {
            let mut running = def.clone();
            running.service.desired_state = DesiredState::Running;
            running.service.shed = false;
            self.create_service(&running).await?;
            return Ok(());
        }
        self.runtime.start_container(&name).await?;
        self.sync_route(def, true).await
    }

    /// Switches the route to maintenance (503), then stops the container gracefully.
    ///
    /// # Errors
    ///
    /// Returns an [`AgentError`] if validation or any port call fails.
    pub async fn stop_service(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
        def.validate()?;
        let name = self.container_name(def)?;
        self.sync_route(def, false).await?;
        self.runtime
            .stop_container(&name, def.service.stop_grace)
            .await?;
        Ok(())
    }

    /// Stops the container gracefully and starts it again. The route keeps proxying.
    ///
    /// # Errors
    ///
    /// Returns an [`AgentError`] if validation or any port call fails.
    pub async fn restart_service(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
        def.validate()?;
        let name = self.container_name(def)?;
        self.runtime
            .stop_container(&name, def.service.stop_grace)
            .await?;
        self.runtime.start_container(&name).await?;
        self.sync_route(def, true).await
    }

    /// Removes the route, then stops and removes the container. Networks are kept:
    /// other services may still use them.
    ///
    /// # Errors
    ///
    /// Returns an [`AgentError`] if any port call fails.
    pub async fn remove_service(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
        let name = self.container_name(def)?;
        self.proxy.remove_route(&self.route_id(def)?).await?;
        if self.runtime.inspect_container(&name).await?.is_some() {
            self.runtime
                .stop_container(&name, def.service.stop_grace)
                .await?;
            self.runtime.remove_container(&name, true).await?;
        }
        Ok(())
    }

    /// Observed state of the service container, if it exists.
    ///
    /// # Errors
    ///
    /// Returns an [`AgentError`] if the runtime fails.
    pub async fn status(
        &self,
        def: &ServiceDefinition,
    ) -> Result<Option<ContainerInfo>, AgentError> {
        let name = self.container_name(def)?;
        Ok(self.runtime.inspect_container(&name).await?)
    }

    async fn ensure_networks(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
        self.runtime
            .ensure_network(&NetworkSpec {
                name: self.naming.project_network(&def.project.name),
                internal: def.project.internal_network,
                labels: Labels::from([(labels::PROJECT.to_owned(), def.project.name.to_string())]),
            })
            .await?;
        if def.service.exposure.is_public() {
            self.runtime
                .ensure_network(&NetworkSpec {
                    name: self.naming.edge_network(),
                    internal: false,
                    labels: Labels::new(),
                })
                .await?;
        }
        Ok(())
    }

    async fn ensure_image(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
        let image = &def.service.image;
        let pull = match self.pull_policy {
            PullPolicy::Always => true,
            PullPolicy::IfMissing => !self.runtime.image_exists(image).await?,
            PullPolicy::Never => false,
        };
        if pull {
            self.runtime.pull_image(image).await?;
        }
        Ok(())
    }

    fn container_spec(
        &self,
        def: &ServiceDefinition,
        name: &str,
    ) -> Result<ContainerSpec, AgentError> {
        let mut env = def.service.env.clone();
        for secret in &def.service.secrets {
            // `validate` guarantees every referenced secret has a value.
            if let Some(value) = def.secrets.get(&secret.key) {
                let value = std::str::from_utf8(value.expose())
                    .map_err(|_| AgentError::SecretEncoding(secret.key.clone()))?;
                env.insert(secret.key.clone(), value);
            }
        }

        let mut networks = vec![NetworkAttachment {
            network: self.naming.project_network(&def.project.name),
            aliases: vec![def.service.name.to_string()],
        }];
        if def.service.exposure.is_public() {
            networks.push(NetworkAttachment {
                network: self.naming.edge_network(),
                aliases: vec![],
            });
        }

        Ok(ContainerSpec {
            name: name.to_owned(),
            image: def.service.image.clone(),
            cmd: None,
            env,
            labels: Labels::from([
                (labels::PROJECT.to_owned(), def.project.name.to_string()),
                (labels::SERVICE.to_owned(), def.service.name.to_string()),
                (labels::SERVICE_ID.to_owned(), def.service.id.to_string()),
                (labels::TIER.to_owned(), def.service.tier.to_string()),
            ]),
            networks,
            published_ports: Vec::new(),
            mounts: Vec::new(),
            restart_policy: RestartPolicy::UnlessStopped,
            stop_grace: def.service.stop_grace,
            memory_limit_bytes: None,
        })
    }

    /// Publishes the route of a public service: proxying when `running`, 503
    /// maintenance otherwise. Removes it for internal services or services without
    /// domains.
    async fn sync_route(&self, def: &ServiceDefinition, running: bool) -> Result<(), AgentError> {
        let id = self.route_id(def)?;
        let port: Option<NonZeroU16> = match def.service.exposure {
            Exposure::Public { port } if !def.domains.is_empty() => Some(port),
            _ => None,
        };
        let Some(port) = port else {
            self.proxy.remove_route(&id).await?;
            return Ok(());
        };
        let target = if running {
            RouteTarget::Upstreams(vec![Upstream::new(self.container_name(def)?, port)])
        } else {
            RouteTarget::Maintenance
        };
        self.proxy
            .upsert_route(&ProxyRoute {
                id,
                hosts: def.domains.iter().map(|d| d.hostname.clone()).collect(),
                target,
            })
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
