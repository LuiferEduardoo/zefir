//! Day-to-day service operations on this node: start, stop, restart, remove, status,
//! logs and route synchronization.
//!
//! Containers are created by deployments ([`crate::Deployer`]): every deployment
//! starts a new, distinctly named container, so the agent records which one is live
//! in its [`InstanceRepository`]. These use cases act on that live container.

use std::collections::HashSet;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex, PoisonError};

use zefir_domain::naming::{ResourceNaming, labels};
use zefir_domain::ports::{
    BoxStream, ContainerInfo, ContainerRuntime, InstanceRepository, Labels, LogLine, LogOptions,
    NetworkSpec, ProxyGateway, ProxyRoute, RouteId, RouteTarget, RuntimeError, Upstream,
};
use zefir_domain::{Exposure, ServiceId, ServiceInstance, ValidationError};

use crate::{AgentError, ServiceDefinition};

/// Runs services on this node.
#[derive(Clone)]
pub struct ServiceManager {
    runtime: Arc<dyn ContainerRuntime>,
    proxy: Arc<dyn ProxyGateway>,
    instances: Arc<dyn InstanceRepository>,
    naming: ResourceNaming,
    deploying: Arc<Mutex<HashSet<ServiceId>>>,
}

/// Marks a service as being deployed until dropped (see
/// [`ServiceManager::is_deploying`]).
#[derive(Debug)]
pub(crate) struct DeployGuard {
    deploying: Arc<Mutex<HashSet<ServiceId>>>,
    service: ServiceId,
}

impl Drop for DeployGuard {
    fn drop(&mut self) {
        self.deploying
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&self.service);
    }
}

impl std::fmt::Debug for ServiceManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceManager")
            .field("naming", &self.naming)
            .finish_non_exhaustive()
    }
}

impl ServiceManager {
    /// Wires a manager from its ports.
    #[must_use]
    pub fn new(
        runtime: Arc<dyn ContainerRuntime>,
        proxy: Arc<dyn ProxyGateway>,
        instances: Arc<dyn InstanceRepository>,
        naming: ResourceNaming,
    ) -> Self {
        Self {
            runtime,
            proxy,
            instances,
            naming,
            deploying: Arc::default(),
        }
    }

    /// `true` while a deployment (or its recovery) of the service runs on this
    /// node. The health monitor skips such services: their containers change.
    #[must_use]
    pub fn is_deploying(&self, service: ServiceId) -> bool {
        self.deploying
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&service)
    }

    pub(crate) fn begin_deploy(&self, service: ServiceId) -> DeployGuard {
        self.deploying
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(service);
        DeployGuard {
            deploying: Arc::clone(&self.deploying),
            service,
        }
    }

    /// The naming scheme in use.
    #[must_use]
    pub fn naming(&self) -> &ResourceNaming {
        &self.naming
    }

    pub(crate) fn runtime(&self) -> &Arc<dyn ContainerRuntime> {
        &self.runtime
    }

    pub(crate) fn proxy(&self) -> &Arc<dyn ProxyGateway> {
        &self.proxy
    }

    pub(crate) fn instances(&self) -> &Arc<dyn InstanceRepository> {
        &self.instances
    }

    /// The Caddy route id of a service.
    ///
    /// # Errors
    ///
    /// Never fails for valid names; mirrors [`ResourceNaming::route_id`].
    pub fn route_id(&self, def: &ServiceDefinition) -> Result<RouteId, ValidationError> {
        self.naming.route_id(&def.project.name, &def.service.name)
    }

    /// The live instance of a service, if it was deployed on this node.
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::Repository`] if the lookup fails.
    pub async fn instance(
        &self,
        def: &ServiceDefinition,
    ) -> Result<Option<ServiceInstance>, AgentError> {
        Ok(self.instances.get(def.service.id).await?)
    }

    async fn live(&self, def: &ServiceDefinition) -> Result<ServiceInstance, AgentError> {
        self.instance(def)
            .await?
            .ok_or_else(|| AgentError::NotDeployed(def.service.name.to_string()))
    }

    /// Starts the live container and routes traffic to it.
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::NotDeployed`] if the service was never deployed, or the
    /// failing port's error.
    pub async fn start_service(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
        def.validate()?;
        let live = self.live(def).await?;
        self.runtime.start_container(&live.container).await?;
        self.publish_route(def, Some(&live), true).await
    }

    /// Switches the route to maintenance (503), then stops the live container
    /// gracefully.
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::NotDeployed`] if the service was never deployed, or the
    /// failing port's error.
    pub async fn stop_service(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
        def.validate()?;
        let live = self.live(def).await?;
        self.publish_route(def, Some(&live), false).await?;
        self.runtime
            .stop_container(&live.container, def.service.stop_grace)
            .await?;
        Ok(())
    }

    /// Stops the live container gracefully and starts it again. The route keeps
    /// proxying (requests fail while the process restarts; deploy for zero
    /// downtime).
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::NotDeployed`] if the service was never deployed, or the
    /// failing port's error.
    pub async fn restart_service(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
        def.validate()?;
        let live = self.live(def).await?;
        self.runtime
            .stop_container(&live.container, def.service.stop_grace)
            .await?;
        self.runtime.start_container(&live.container).await?;
        self.publish_route(def, Some(&live), true).await
    }

    /// Removes the route, every container of the service (live, candidates,
    /// migrations) and the live-instance record. Networks are kept: other services
    /// may still use them.
    ///
    /// # Errors
    ///
    /// Returns the failing port's error.
    pub async fn remove_service(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
        self.proxy.remove_route(&self.route_id(def)?).await?;
        for container in self.service_containers(def).await? {
            self.runtime
                .stop_container(&container.name, def.service.stop_grace)
                .await?;
            self.runtime.remove_container(&container.name, true).await?;
        }
        self.instances.delete(def.service.id).await?;
        Ok(())
    }

    /// Observed state of the live container, if any.
    ///
    /// # Errors
    ///
    /// Returns the failing port's error.
    pub async fn status(
        &self,
        def: &ServiceDefinition,
    ) -> Result<Option<ContainerInfo>, AgentError> {
        match self.instance(def).await? {
            Some(live) => Ok(self.runtime.inspect_container(&live.container).await?),
            None => Ok(None),
        }
    }

    /// Streams the output of the service's live container (see
    /// [`ContainerRuntime::logs`]).
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::NotDeployed`] if the service was never deployed, or
    /// [`AgentError::Repository`] if the lookup fails. Runtime failures (such as a
    /// container removed meanwhile) arrive as items of the stream.
    pub async fn logs(
        &self,
        def: &ServiceDefinition,
        options: LogOptions,
    ) -> Result<BoxStream<'static, Result<LogLine, RuntimeError>>, AgentError> {
        let live = self.live(def).await?;
        Ok(self.runtime.logs(&live.container, options))
    }

    /// Makes the service's route match its definition and live instance: proxying
    /// to the live container when it should run, 503 maintenance when it is stopped,
    /// shed or not deployed yet, and no route for internal services or services
    /// without domains.
    ///
    /// # Errors
    ///
    /// Returns the failing port's error.
    pub async fn sync_route(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
        let live = self.instance(def).await?;
        self.publish_route(def, live.as_ref(), def.should_run())
            .await
    }

    /// Every container (any role, any state) labeled with this service's id.
    pub(crate) async fn service_containers(
        &self,
        def: &ServiceDefinition,
    ) -> Result<Vec<ContainerInfo>, AgentError> {
        Ok(self
            .runtime
            .list_containers(&Labels::from([(
                labels::SERVICE_ID.to_owned(),
                def.service.id.to_string(),
            )]))
            .await?)
    }

    /// Creates the project network (and the edge network for public services).
    pub(crate) async fn ensure_networks(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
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

    /// The public port and hostnames of a routed service; `None` when it has no
    /// route (internal, or public without domains).
    pub(crate) fn routing(def: &ServiceDefinition) -> Option<NonZeroU16> {
        match def.service.exposure {
            Exposure::Public { port } if !def.domains.is_empty() => Some(port),
            _ => None,
        }
    }

    /// The full route of a service proxying to `container`.
    pub(crate) fn route_to(
        &self,
        def: &ServiceDefinition,
        target: RouteTarget,
    ) -> Result<ProxyRoute, AgentError> {
        Ok(ProxyRoute {
            id: self.route_id(def)?,
            hosts: def.domains.iter().map(|d| d.hostname.clone()).collect(),
            target,
        })
    }

    async fn publish_route(
        &self,
        def: &ServiceDefinition,
        live: Option<&ServiceInstance>,
        running: bool,
    ) -> Result<(), AgentError> {
        let Some(port) = Self::routing(def) else {
            self.proxy.remove_route(&self.route_id(def)?).await?;
            return Ok(());
        };
        let target = match live {
            Some(live) if running => {
                RouteTarget::Upstreams(vec![Upstream::new(live.container.clone(), port)])
            }
            _ => RouteTarget::Maintenance,
        };
        self.proxy
            .upsert_route(&self.route_to(def, target)?)
            .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
