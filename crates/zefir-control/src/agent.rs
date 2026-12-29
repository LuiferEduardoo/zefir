//! The link between the Control Plane and the agent of a node.
//!
//! The Control Plane owns intent and history; the agent executes on its node. Use
//! cases talk to the agent only through [`NodeAgent`], so all-in-one mode (the agent
//! embedded in-process, [`InProcessAgent`]) and remote agents over gRPC (M6) are
//! interchangeable.

use async_trait::async_trait;
use zefir_agent::monitor::ServiceHealth;
use zefir_agent::node::{NodeOps, backups_disabled, monitoring_disabled, shedding_disabled};
use zefir_agent::shedding::ShedStatus;
use zefir_agent::{AgentError, DeployRequest, ServiceDefinition};
use zefir_domain::Deployment;
use zefir_domain::backup::{DeleteBackup, RestoreBackup, RunBackup};
use zefir_domain::monitor::{MetricSeries, MetricsQuery};
use zefir_domain::ports::LogOptions;
use zefir_domain::shedding::ShedPolicy;

pub use zefir_agent::node::LogLines;

/// What the Control Plane can ask of a node's agent.
#[async_trait]
pub trait NodeAgent: Send + Sync {
    /// Whether the node can be reached right now. An embedded agent always
    /// can; a remote one only while its node holds a session. A deploy to a
    /// node that cannot be reached fails at once ("node offline").
    fn is_connected(&self) -> bool {
        true
    }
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
    /// Whether the node can back up databases. A remote agent older than that
    /// cannot; for one that is offline the answer is `false` too, so ask
    /// [`Self::is_connected`] first.
    fn supports_backups(&self) -> bool {
        false
    }
    /// Whether the node routes domains with a path. A remote agent older than
    /// that ignores them; ask [`Self::is_connected`] too, as for
    /// [`Self::supports_backups`].
    fn supports_path_routing(&self) -> bool {
        false
    }
    /// Starts a backup; its progress is reported apart.
    async fn run_backup(
        &self,
        _definition: ServiceDefinition,
        _run: RunBackup,
    ) -> Result<(), AgentError> {
        Err(backups_disabled())
    }
    /// Starts a restore; its progress is reported apart.
    async fn restore_backup(
        &self,
        _definition: ServiceDefinition,
        _restore: RestoreBackup,
    ) -> Result<(), AgentError> {
        Err(backups_disabled())
    }
    /// Deletes one stored backup; a missing one is a success.
    async fn delete_backup(&self, _delete: DeleteBackup) -> Result<(), AgentError> {
        Err(backups_disabled())
    }
}

/// The agent embedded in the Control Plane process (`--with-agent`): a thin
/// wrapper over the node's [`NodeOps`], which hold the shed-aware logic shared
/// with remote agents.
#[derive(Debug, Clone)]
pub struct InProcessAgent(NodeOps);

impl InProcessAgent {
    /// Serves the Control Plane's requests with `ops`.
    #[must_use]
    pub fn new(ops: NodeOps) -> Self {
        Self(ops)
    }
}

impl From<NodeOps> for InProcessAgent {
    fn from(ops: NodeOps) -> Self {
        Self::new(ops)
    }
}

#[async_trait]
impl NodeAgent for InProcessAgent {
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        self.0.deploy(request).await
    }

    async fn recover(
        &self,
        deployment: Deployment,
        definition: ServiceDefinition,
    ) -> Result<Deployment, AgentError> {
        self.0.recover(deployment, definition).await
    }

    async fn start(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.0.start(definition).await
    }

    async fn stop(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.0.stop(definition).await
    }

    async fn restart(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.0.restart(definition).await
    }

    async fn remove(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.0.remove(definition).await
    }

    async fn sync_route(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.0.sync_route(definition).await
    }

    async fn logs(
        &self,
        definition: ServiceDefinition,
        options: LogOptions,
    ) -> Result<LogLines, AgentError> {
        self.0.logs(definition, options).await
    }

    async fn metrics(&self, query: MetricsQuery) -> Result<MetricSeries, AgentError> {
        self.0.metrics(query).await
    }

    async fn health(&self) -> Result<Vec<ServiceHealth>, AgentError> {
        self.0.health()
    }

    async fn shedding(&self) -> Result<ShedStatus, AgentError> {
        self.0.shedding()
    }

    async fn set_shed_policy(&self, policy: ShedPolicy) -> Result<ShedStatus, AgentError> {
        self.0.set_shed_policy(policy).await
    }

    async fn reset_shed_policy(&self) -> Result<ShedStatus, AgentError> {
        self.0.reset_shed_policy().await
    }

    async fn release_all_shed(&self) -> Result<ShedStatus, AgentError> {
        self.0.release_all_shed().await
    }

    async fn pause_shedding(&self, paused: bool) -> Result<ShedStatus, AgentError> {
        self.0.pause_shedding(paused).await
    }

    fn supports_backups(&self) -> bool {
        true
    }

    fn supports_path_routing(&self) -> bool {
        true
    }

    async fn run_backup(
        &self,
        definition: ServiceDefinition,
        run: RunBackup,
    ) -> Result<(), AgentError> {
        self.0.run_backup(definition, run).await
    }

    async fn restore_backup(
        &self,
        definition: ServiceDefinition,
        restore: RestoreBackup,
    ) -> Result<(), AgentError> {
        self.0.restore_backup(definition, restore).await
    }

    async fn delete_backup(&self, delete: DeleteBackup) -> Result<(), AgentError> {
        self.0.delete_backup(delete).await
    }
}
