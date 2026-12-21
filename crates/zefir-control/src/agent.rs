//! The link between the Control Plane and the agent of a node.
//!
//! The Control Plane owns intent and history; the agent executes on its node. Use
//! cases talk to the agent only through [`NodeAgent`], so all-in-one mode (the agent
//! embedded in-process, [`InProcessAgent`]) and remote agents over gRPC (M6) are
//! interchangeable.

use std::sync::Arc;

use async_trait::async_trait;
use futures_util::{StreamExt as _, TryStreamExt as _};
use zefir_agent::monitor::{Monitor, ServiceHealth};
use zefir_agent::shedding::ShedStatus;
use zefir_agent::{
    AgentError, DeployRequest, Deployer, ServiceDefinition, ServiceManager, Shedder,
};
use zefir_domain::Deployment;
use zefir_domain::monitor::{MetricSeries, MetricsQuery};
use zefir_domain::ports::{BoxStream, LogLine, LogOptions};
use zefir_domain::shedding::ShedPolicy;

fn monitoring_disabled() -> AgentError {
    AgentError::Unavailable("monitoring is not running on this node".to_owned())
}

/// The output of a service's live container, as streamed by its agent. The
/// stream ends when the output does (immediately without `follow`); dropping it
/// stops reading from the container runtime.
pub type LogLines = BoxStream<'static, Result<LogLine, AgentError>>;

fn shedding_disabled() -> AgentError {
    AgentError::Unavailable("priority shedding is not running on this node".to_owned())
}

/// What the Control Plane can ask of a node's agent.
#[async_trait]
pub trait NodeAgent: Send + Sync {
    /// Runs a queued deployment to completion.
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError>;
    /// Cleans up a deployment interrupted by a restart.
    async fn recover(
        &self,
        deployment: Deployment,
        definition: ServiceDefinition,
    ) -> Result<Deployment, AgentError>;
    /// Starts the live container of a service.
    async fn start(&self, definition: ServiceDefinition) -> Result<(), AgentError>;
    /// Stops the live container of a service (its domains answer 503).
    async fn stop(&self, definition: ServiceDefinition) -> Result<(), AgentError>;
    /// Restarts the live container of a service.
    async fn restart(&self, definition: ServiceDefinition) -> Result<(), AgentError>;
    /// Removes every container and the route of a service.
    async fn remove(&self, definition: ServiceDefinition) -> Result<(), AgentError>;
    /// Re-publishes the route of a service (after its domains changed).
    async fn sync_route(&self, definition: ServiceDefinition) -> Result<(), AgentError>;
    /// Streams the output of the live container of a service. The agent owns
    /// runtime truth: it resolves the live container and reads it from the
    /// container runtime.
    async fn logs(
        &self,
        _definition: ServiceDefinition,
        _options: LogOptions,
    ) -> Result<LogLines, AgentError> {
        Err(AgentError::Unavailable(
            "this agent cannot stream logs".to_owned(),
        ))
    }
    /// Metrics of the node or one of its services.
    async fn metrics(&self, _query: MetricsQuery) -> Result<MetricSeries, AgentError> {
        Err(monitoring_disabled())
    }
    /// The health of every monitored service on the node.
    async fn health(&self) -> Result<Vec<ServiceHealth>, AgentError> {
        Err(monitoring_disabled())
    }
    /// The node's Priority Shedding state and policy.
    async fn shedding(&self) -> Result<ShedStatus, AgentError> {
        Err(shedding_disabled())
    }
    /// Overrides the node's shedding policy (persisted on the node).
    async fn set_shed_policy(&self, _policy: ShedPolicy) -> Result<ShedStatus, AgentError> {
        Err(shedding_disabled())
    }
    /// Drops the policy override: the node's configuration applies again.
    async fn reset_shed_policy(&self) -> Result<ShedStatus, AgentError> {
        Err(shedding_disabled())
    }
    /// Restores every shed service now.
    async fn release_all_shed(&self) -> Result<ShedStatus, AgentError> {
        Err(shedding_disabled())
    }
    /// Pauses or resumes automatic shedding.
    async fn pause_shedding(&self, _paused: bool) -> Result<ShedStatus, AgentError> {
        Err(shedding_disabled())
    }
}

/// The agent embedded in the Control Plane process (`--with-agent`).
#[derive(Debug, Clone)]
pub struct InProcessAgent {
    deployer: Deployer,
    manager: ServiceManager,
    monitor: Option<Arc<Monitor>>,
    shedder: Option<Arc<Shedder>>,
}

impl InProcessAgent {
    /// Wraps the agent use cases.
    #[must_use]
    pub fn new(deployer: Deployer, manager: ServiceManager) -> Self {
        Self {
            deployer,
            manager,
            monitor: None,
            shedder: None,
        }
    }

    /// Serves metrics and health from the node's monitor.
    #[must_use]
    pub fn with_monitor(mut self, monitor: Arc<Monitor>) -> Self {
        self.monitor = Some(monitor);
        self
    }

    /// Coordinates operations with the node's shedder (see
    /// [`zefir_agent::shedding`]): definitions get the agent's `shed` flag, a
    /// manual start/restart releases a shed service (pinned until shedding ends)
    /// and a manual stop or removal forgets it.
    #[must_use]
    pub fn with_shedder(mut self, shedder: Arc<Shedder>) -> Self {
        self.shedder = Some(shedder);
        self
    }

    fn overlay(&self, mut definition: ServiceDefinition) -> ServiceDefinition {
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
}

#[async_trait]
impl NodeAgent for InProcessAgent {
    async fn deploy(&self, mut request: DeployRequest) -> Result<Deployment, AgentError> {
        // A shed service fails validation without touching the node (the
        // Control Plane already refuses it with 409; this closes the race).
        request.definition = self.overlay(request.definition);
        self.deployer.run(request).await
    }

    async fn recover(
        &self,
        deployment: Deployment,
        definition: ServiceDefinition,
    ) -> Result<Deployment, AgentError> {
        self.deployer.recover(deployment, &definition).await
    }

    async fn start(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.release(&definition).await;
        let definition = self.overlay(definition);
        self.manager.start_service(&definition).await
    }

    async fn stop(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.forget(&definition).await;
        self.manager.stop_service(&definition).await
    }

    async fn restart(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.release(&definition).await;
        let definition = self.overlay(definition);
        self.manager.restart_service(&definition).await
    }

    async fn remove(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.forget(&definition).await;
        self.manager.remove_service(&definition).await
    }

    async fn sync_route(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        let definition = self.overlay(definition);
        self.manager.sync_route(&definition).await
    }

    async fn logs(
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

    async fn metrics(&self, query: MetricsQuery) -> Result<MetricSeries, AgentError> {
        self.monitor
            .as_ref()
            .ok_or_else(monitoring_disabled)?
            .metrics(query)
            .await
    }

    async fn health(&self) -> Result<Vec<ServiceHealth>, AgentError> {
        Ok(self
            .monitor
            .as_ref()
            .ok_or_else(monitoring_disabled)?
            .health())
    }

    async fn shedding(&self) -> Result<ShedStatus, AgentError> {
        Ok(self.shedder()?.status())
    }

    async fn set_shed_policy(&self, policy: ShedPolicy) -> Result<ShedStatus, AgentError> {
        self.shedder()?.set_policy(policy).await
    }

    async fn reset_shed_policy(&self) -> Result<ShedStatus, AgentError> {
        self.shedder()?.reset_policy().await
    }

    async fn release_all_shed(&self) -> Result<ShedStatus, AgentError> {
        self.shedder()?.release_all().await
    }

    async fn pause_shedding(&self, paused: bool) -> Result<ShedStatus, AgentError> {
        Ok(self.shedder()?.set_paused(paused).await)
    }
}
