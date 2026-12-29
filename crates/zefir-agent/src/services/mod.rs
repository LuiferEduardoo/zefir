//! Day-to-day service operations on this node: start, stop, restart, remove, status,
//! logs and route synchronization.
//!
//! Every route write of a service goes through one lock and counts as a new
//! "route epoch" of the service (so does the start of a deployment), so the
//! [`RouteKeeper`](crate::routes::RouteKeeper) can tell that a route changed
//! under it and never overwrites a newer write with a stale repair.
//!
//! Containers are created by deployments ([`crate::Deployer`]): every deployment
//! starts a new, distinctly named container, so the agent records which one is live
//! in its [`InstanceRepository`]. These use cases act on that live container.

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tracing::{info, warn};
use zefir_domain::naming::{ResourceNaming, labels};
use zefir_domain::ports::{
    BoxStream, ContainerInfo, ContainerRuntime, InstanceRepository, Labels, LogLine, LogOptions,
    NetworkSpec, ProxyGateway, ProxyRoute, RouteId, RouteTarget, RuntimeError, Upstream,
};
use zefir_domain::routing::{ExpectedRoute, RouteRepair};
use zefir_domain::{
    Exposure, ProjectName, ServiceDomain, ServiceId, ServiceInstance, ValidationError,
};

use crate::{AgentError, ServiceDefinition};

/// Runs services on this node.
#[derive(Clone)]
pub struct ServiceManager {
    runtime: Arc<dyn ContainerRuntime>,
    proxy: Arc<dyn ProxyGateway>,
    instances: Arc<dyn InstanceRepository>,
    naming: ResourceNaming,
    activity: Arc<Mutex<Activity>>,
    routes: Arc<RouteLedger>,
}

/// What is happening to the services of this node now.
#[derive(Debug, Default)]
struct Activity {
    /// Services being deployed, with their project.
    deploying: HashMap<ServiceId, ProjectName>,
    /// Services whose database is being dumped or restored.
    jobs: HashSet<ServiceId>,
}

fn lock(activity: &Mutex<Activity>) -> MutexGuard<'_, Activity> {
    activity.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Serializes the route writes of a node and counts them per service.
#[derive(Debug, Default)]
struct RouteLedger {
    /// Held while a route is written.
    writes: tokio::sync::Mutex<()>,
    /// The route epoch of each service: bumped by every route write and by the
    /// start of every deployment.
    epochs: Mutex<HashMap<ServiceId, u64>>,
}

impl RouteLedger {
    fn bump(&self, service: ServiceId) {
        *self
            .epochs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(service)
            .or_default() += 1;
    }

    fn epoch(&self, service: ServiceId) -> u64 {
        self.epochs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&service)
            .copied()
            .unwrap_or_default()
    }
}

/// The route epochs of every service at one moment (see
/// [`ServiceManager::route_epochs`]).
#[derive(Debug, Clone, Default)]
pub struct RouteEpochs(HashMap<ServiceId, u64>);

impl RouteEpochs {
    /// The epoch of `service` (`0` before its first route write).
    #[must_use]
    pub fn get(&self, service: ServiceId) -> u64 {
        self.0.get(&service).copied().unwrap_or_default()
    }
}

/// Marks a service as being deployed until dropped (see
/// [`ServiceManager::is_deploying`]).
#[derive(Debug)]
pub(crate) struct DeployGuard {
    activity: Arc<Mutex<Activity>>,
    service: ServiceId,
}

impl Drop for DeployGuard {
    fn drop(&mut self) {
        lock(&self.activity).deploying.remove(&self.service);
    }
}

/// Marks a service as having a backup or restore running until dropped (see
/// [`ServiceManager::has_job`]).
#[derive(Debug)]
pub(crate) struct JobGuard {
    activity: Arc<Mutex<Activity>>,
    service: ServiceId,
}

impl Drop for JobGuard {
    fn drop(&mut self) {
        lock(&self.activity).jobs.remove(&self.service);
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
            activity: Arc::default(),
            routes: Arc::default(),
        }
    }

    /// `true` while a deployment (or its recovery) of the service runs on this
    /// node. The health monitor skips such services: their containers change.
    #[must_use]
    pub fn is_deploying(&self, service: ServiceId) -> bool {
        lock(&self.activity).deploying.contains_key(&service)
    }

    /// `true` while a backup or a restore of the service runs on this node.
    /// Priority Shedding and the automatic restarts leave such a service
    /// alone: stopping it would break the job.
    #[must_use]
    pub fn has_job(&self, service: ServiceId) -> bool {
        lock(&self.activity).jobs.contains(&service)
    }

    /// Marks a backup or restore of `service` as running; `None` while the
    /// service is being deployed or has another job.
    pub(crate) fn try_begin_job(&self, service: ServiceId) -> Option<JobGuard> {
        let mut activity = lock(&self.activity);
        if activity.deploying.contains_key(&service) || !activity.jobs.insert(service) {
            return None;
        }
        Some(JobGuard {
            activity: Arc::clone(&self.activity),
            service,
        })
    }

    /// `true` while any service of `project` is being deployed on this node.
    fn is_deploying_into(&self, project: &ProjectName) -> bool {
        lock(&self.activity)
            .deploying
            .values()
            .any(|p| p == project)
    }

    /// Marks a deployment of the service as running; `None` while it has a
    /// backup or restore running.
    pub(crate) fn try_begin_deploy(&self, def: &ServiceDefinition) -> Option<DeployGuard> {
        let mut activity = lock(&self.activity);
        if activity.jobs.contains(&def.service.id) {
            return None;
        }
        Some(self.mark_deploying(&mut activity, def))
    }

    pub(crate) fn begin_deploy(&self, def: &ServiceDefinition) -> DeployGuard {
        self.mark_deploying(&mut lock(&self.activity), def)
    }

    fn mark_deploying(&self, activity: &mut Activity, def: &ServiceDefinition) -> DeployGuard {
        let service = def.service.id;
        activity.deploying.insert(service, def.project.name.clone());
        // A route repair computed before the deployment started is stale.
        self.routes.bump(service);
        DeployGuard {
            activity: Arc::clone(&self.activity),
            service,
        }
    }

    /// Takes the node's route write lock and starts a new route epoch of
    /// `service`. Hold the guard while writing the service's route.
    pub(crate) async fn route_write(&self, service: ServiceId) -> tokio::sync::MutexGuard<'_, ()> {
        let guard = self.routes.writes.lock().await;
        self.routes.bump(service);
        guard
    }

    /// The route epoch of every service now. A route repair planned after this
    /// snapshot is applied only if the service's epoch did not move since (see
    /// [`Self::repair_route`]).
    #[must_use]
    pub fn route_epochs(&self) -> RouteEpochs {
        RouteEpochs(
            self.routes
                .epochs
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
        )
    }

    /// Applies `repair` to the route of `service`, unless the service is being
    /// deployed or its route was written since `seen` (its epoch when the repair
    /// was planned). Returns `false` when it was skipped: the next check plans
    /// again from fresh state.
    ///
    /// # Errors
    ///
    /// The proxy's error.
    pub async fn repair_route(
        &self,
        service: ServiceId,
        seen: &RouteEpochs,
        repair: &RouteRepair,
    ) -> Result<bool, AgentError> {
        let _write = self.routes.writes.lock().await;
        if self.is_deploying(service) || self.routes.epoch(service) != seen.get(service) {
            return Ok(false);
        }
        match repair {
            RouteRepair::Create(route) | RouteRepair::Replace(route) => {
                self.proxy.upsert_route(route).await?;
            }
            RouteRepair::Remove(id) => self.proxy.remove_route(id).await?,
        }
        Ok(true)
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
    /// migrations) and the live-instance record. Then removes the project
    /// network if no container is left on it (see
    /// [`Self::prune_project_network`]); the edge network is always kept.
    ///
    /// # Errors
    ///
    /// Returns the failing port's error.
    pub async fn remove_service(&self, def: &ServiceDefinition) -> Result<(), AgentError> {
        let route = self.route_id(def)?;
        {
            let _write = self.route_write(def.service.id).await;
            self.proxy.remove_route(&route).await?;
        }
        for container in self.service_containers(def).await? {
            self.runtime
                .stop_container(&container.name, def.service.stop_grace)
                .await?;
            self.runtime.remove_container(&container.name, true).await?;
        }
        self.instances.delete(def.service.id).await?;
        self.prune_project_network(&def.project.name).await;
        Ok(())
    }

    /// Removes the network of `project` once no managed container (running or
    /// not) is attached to it and no deployment into the project runs on this
    /// node, so deleting a project's last service (or the project) leaves no
    /// network behind. Docker itself refuses while any other container is
    /// attached. Best effort: a network still in use, or a failure, is logged
    /// and kept. Removing a missing network succeeds, so this is idempotent.
    async fn prune_project_network(&self, project: &ProjectName) {
        let network = self.naming.project_network(project);
        if self.is_deploying_into(project) {
            info!(%network, "project network kept: a deployment into the project is running");
            return;
        }
        let in_use = match self.runtime.list_containers(&Labels::new()).await {
            Ok(containers) => containers
                .iter()
                .filter(|c| c.networks.contains(&network))
                .map(|c| c.name.clone())
                .collect::<Vec<_>>(),
            Err(err) => {
                warn!(%network, error = %err, "project network kept: could not list containers");
                return;
            }
        };
        if !in_use.is_empty() {
            info!(%network, containers = ?in_use, "project network kept: containers still use it");
            return;
        }
        match self.runtime.remove_network(&network).await {
            Ok(()) => info!(%network, "project network removed"),
            Err(err) => warn!(%network, error = %err, "could not remove the project network"),
        }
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

    /// The route the service should have now, as [`Self::sync_route`] would
    /// write it: to the live container when it should run, the `503`
    /// maintenance response when it is stopped, shed or not deployed yet, and
    /// none for internal services or services without domains.
    ///
    /// # Errors
    ///
    /// Returns [`AgentError::Repository`] if the live instance cannot be read.
    pub async fn desired_route(
        &self,
        def: &ServiceDefinition,
    ) -> Result<ExpectedRoute, AgentError> {
        let live = self.instance(def).await?;
        self.expected_route(def, live.as_ref(), def.should_run())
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
        Ok(ProxyRoute::new(
            self.route_id(def)?,
            def.domains.iter().map(ServiceDomain::route_match),
            target,
        ))
    }

    /// The route of a service whose live instance is `live`, proxying to it
    /// when `running`.
    fn expected_route(
        &self,
        def: &ServiceDefinition,
        live: Option<&ServiceInstance>,
        running: bool,
    ) -> Result<ExpectedRoute, AgentError> {
        let Some(port) = Self::routing(def) else {
            return Ok(ExpectedRoute::Absent(self.route_id(def)?));
        };
        let target = match live {
            Some(live) if running => {
                RouteTarget::Upstreams(vec![Upstream::new(live.container.clone(), port)])
            }
            _ => RouteTarget::Maintenance,
        };
        Ok(ExpectedRoute::Present(self.route_to(def, target)?))
    }

    async fn publish_route(
        &self,
        def: &ServiceDefinition,
        live: Option<&ServiceInstance>,
        running: bool,
    ) -> Result<(), AgentError> {
        let expected = self.expected_route(def, live, running)?;
        let _write = self.route_write(def.service.id).await;
        match expected {
            ExpectedRoute::Absent(id) => self.proxy.remove_route(&id).await?,
            ExpectedRoute::Present(route) => self.proxy.upsert_route(&route).await?,
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
