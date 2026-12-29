//! The operations a node performs on behalf of its Control Plane, coordinated
//! with Priority Shedding.

use std::sync::Arc;

use futures_util::{StreamExt as _, TryStreamExt as _};
use zefir_domain::Deployment;
use zefir_domain::backup::{DeleteBackup, RestoreBackup, RunBackup};
use zefir_domain::monitor::{MetricSeries, MetricsQuery};
use zefir_domain::ports::{BoxStream, LogLine, LogOptions};
use zefir_domain::shedding::ShedPolicy;

use crate::backup::BackupRunner;
use crate::monitor::{Monitor, ServiceHealth};
use crate::shedding::ShedStatus;
use crate::{AgentError, DeployRequest, Deployer, ServiceDefinition, ServiceManager, Shedder};

/// The output of a service's live container. The stream ends when the output
/// does (immediately without `follow`); dropping it stops reading from the
/// container runtime.
pub type LogLines = BoxStream<'static, Result<LogLine, AgentError>>;

/// The error of a metrics or health request on a node without a monitor.
#[must_use]
pub fn monitoring_disabled() -> AgentError {
    AgentError::Unavailable("monitoring is not running on this node".to_owned())
}

/// The error of a shedding request on a node without a shedder.
#[must_use]
pub fn shedding_disabled() -> AgentError {
    AgentError::Unavailable("priority shedding is not running on this node".to_owned())
}

/// The error of a backup request on a node without a backup runner.
#[must_use]
pub fn backups_disabled() -> AgentError {
    AgentError::Unavailable("backups are not running on this node".to_owned())
}

/// Every command and query a node serves, over its use cases.
///
/// With a shedder (see [`crate::shedding`]), definitions get the agent's `shed`
/// flag, a manual start/restart releases a shed service (pinned until shedding
/// ends) and a manual stop or removal forgets it. This logic is shared by every
/// transport to the node, so the embedded agent and remote agents behave alike.
#[derive(Debug, Clone)]
pub struct NodeOps {
    deployer: Deployer,
    manager: ServiceManager,
    monitor: Option<Arc<Monitor>>,
    shedder: Option<Arc<Shedder>>,
    backups: Option<Arc<BackupRunner>>,
}

impl NodeOps {
    /// Wraps the deploy and service use cases (without monitoring or shedding).
    #[must_use]
    pub fn new(deployer: Deployer, manager: ServiceManager) -> Self {
        Self {
            deployer,
            manager,
            monitor: None,
            shedder: None,
            backups: None,
        }
    }

    /// Serves metrics and health from the node's monitor.
    #[must_use]
    pub fn with_monitor(mut self, monitor: Arc<Monitor>) -> Self {
        self.monitor = Some(monitor);
        self
    }

    /// Coordinates operations with the node's shedder.
    #[must_use]
    pub fn with_shedder(mut self, shedder: Arc<Shedder>) -> Self {
        self.shedder = Some(shedder);
        self
    }

    /// Runs database backups and restores on the node.
    #[must_use]
    pub fn with_backups(mut self, backups: Arc<BackupRunner>) -> Self {
        self.backups = Some(backups);
        self
    }

    /// Sets the agent's `shed` flag on `definition` (unchanged without a
    /// shedder).
    #[must_use]
    pub fn overlay(&self, mut definition: ServiceDefinition) -> ServiceDefinition {
        if let Some(shedder) = &self.shedder {
            shedder.overlay(&mut definition);
        }
        definition
    }

    async fn release(&self, definition: &ServiceDefinition) {
        if let Some(shedder) = &self.shedder {
            shedder.release(definition.service.id).await;
        }
    }

    async fn forget(&self, definition: &ServiceDefinition) {
        if let Some(shedder) = &self.shedder {
            shedder.forget(definition.service.id).await;
        }
    }

    fn shedder(&self) -> Result<&Arc<Shedder>, AgentError> {
        self.shedder.as_ref().ok_or_else(shedding_disabled)
    }

    fn backups(&self) -> Result<&Arc<BackupRunner>, AgentError> {
        self.backups.as_ref().ok_or_else(backups_disabled)
    }

    fn monitor(&self) -> Result<&Arc<Monitor>, AgentError> {
        self.monitor.as_ref().ok_or_else(monitoring_disabled)
    }

    /// Runs a queued deployment to completion. A shed service fails validation
    /// without touching the node.
    ///
    /// # Errors
    ///
    /// The deployer's error.
    pub async fn deploy(&self, mut request: DeployRequest) -> Result<Deployment, AgentError> {
        // The Control Plane already refuses a shed service with 409; this
        // closes the race.
        request.definition = self.overlay(request.definition);
        self.deployer.run(request).await
    }

    /// Cleans up a deployment interrupted by a restart.
    ///
    /// # Errors
    ///
    /// The deployer's error.
    pub async fn recover(
        &self,
        deployment: Deployment,
        definition: ServiceDefinition,
    ) -> Result<Deployment, AgentError> {
        self.deployer.recover(deployment, &definition).await
    }

    /// Starts the live container of a service, releasing it if it was shed.
    ///
    /// # Errors
    ///
    /// The service manager's error.
    pub async fn start(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.release(&definition).await;
        let definition = self.overlay(definition);
        self.manager.start_service(&definition).await
    }

    /// Stops the live container of a service; the shedder forgets it.
    ///
    /// # Errors
    ///
    /// The service manager's error.
    pub async fn stop(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.forget(&definition).await;
        self.manager.stop_service(&definition).await
    }

    /// Restarts the live container of a service, releasing it if it was shed.
    ///
    /// # Errors
    ///
    /// The service manager's error.
    pub async fn restart(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.release(&definition).await;
        let definition = self.overlay(definition);
        self.manager.restart_service(&definition).await
    }

    /// Removes every container and the route of a service; the shedder forgets
    /// it.
    ///
    /// # Errors
    ///
    /// The service manager's error.
    pub async fn remove(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.forget(&definition).await;
        self.manager.remove_service(&definition).await
    }

    /// Re-publishes the route of a service (after its domains changed).
    ///
    /// # Errors
    ///
    /// The service manager's error.
    pub async fn sync_route(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        let definition = self.overlay(definition);
        self.manager.sync_route(&definition).await
    }

    /// Streams the output of the live container of a service.
    ///
    /// # Errors
    ///
    /// The service manager's error.
    pub async fn logs(
        &self,
        definition: ServiceDefinition,
        options: LogOptions,
    ) -> Result<LogLines, AgentError> {
        Ok(self
            .manager
            .logs(&definition, options)
            .await?
            .map_err(AgentError::from)
            .boxed())
    }

    /// Starts a backup of a service's database and returns at once; a job
    /// already known is not started again.
    ///
    /// # Errors
    ///
    /// [`backups_disabled`] without a runner, or the runner's error.
    pub async fn run_backup(
        &self,
        definition: ServiceDefinition,
        run: RunBackup,
    ) -> Result<(), AgentError> {
        self.backups()?.back_up(definition, run).await
    }

    /// Starts a restore into a service's database and returns at once; a job
    /// already known is not started again.
    ///
    /// # Errors
    ///
    /// [`backups_disabled`] without a runner, or the runner's error.
    pub async fn restore_backup(
        &self,
        definition: ServiceDefinition,
        restore: RestoreBackup,
    ) -> Result<(), AgentError> {
        self.backups()?.restore(definition, restore).await
    }

    /// Deletes one stored backup; a missing one is a success.
    ///
    /// # Errors
    ///
    /// [`backups_disabled`] without a runner, or the destination's error.
    pub async fn delete_backup(&self, delete: DeleteBackup) -> Result<(), AgentError> {
        self.backups()?.delete(delete).await
    }

    /// Metrics of the node or one of its services.
    ///
    /// # Errors
    ///
    /// [`monitoring_disabled`] without a monitor, or the monitor's error.
    pub async fn metrics(&self, query: MetricsQuery) -> Result<MetricSeries, AgentError> {
        self.monitor()?.metrics(query).await
    }

    /// The health of every monitored service on the node.
    ///
    /// # Errors
    ///
    /// [`monitoring_disabled`] without a monitor.
    pub fn health(&self) -> Result<Vec<ServiceHealth>, AgentError> {
        Ok(self.monitor()?.health())
    }

    /// The node's Priority Shedding state and policy.
    ///
    /// # Errors
    ///
    /// [`shedding_disabled`] without a shedder.
    pub fn shedding(&self) -> Result<ShedStatus, AgentError> {
        Ok(self.shedder()?.status())
    }

    /// Overrides the node's shedding policy (persisted on the node).
    ///
    /// # Errors
    ///
    /// [`shedding_disabled`] without a shedder, or the shedder's error.
    pub async fn set_shed_policy(&self, policy: ShedPolicy) -> Result<ShedStatus, AgentError> {
        self.shedder()?.set_policy(policy).await
    }

    /// Drops the policy override: the node's configuration applies again.
    ///
    /// # Errors
    ///
    /// [`shedding_disabled`] without a shedder, or the shedder's error.
    pub async fn reset_shed_policy(&self) -> Result<ShedStatus, AgentError> {
        self.shedder()?.reset_policy().await
    }

    /// Restores every shed service now.
    ///
    /// # Errors
    ///
    /// [`shedding_disabled`] without a shedder, or the shedder's error.
    pub async fn release_all_shed(&self) -> Result<ShedStatus, AgentError> {
        self.shedder()?.release_all().await
    }

    /// Pauses or resumes automatic shedding.
    ///
    /// # Errors
    ///
    /// [`shedding_disabled`] without a shedder.
    pub async fn pause_shedding(&self, paused: bool) -> Result<ShedStatus, AgentError> {
        Ok(self.shedder()?.set_paused(paused).await)
    }
}
