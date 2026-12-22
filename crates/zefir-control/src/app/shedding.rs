//! Priority Shedding use cases: a node's status, its policy and operator
//! actions. The agent of each node owns its shedding; the Control Plane only
//! relays.

use std::collections::{BTreeSet, HashSet};

use zefir_agent::shedding::ShedStatus;
use zefir_domain::{NodeId, Service, ServiceId};

pub use zefir_agent::node::{RecoveryInput, ShedPolicyInput, TriggerInput};

use super::placement::placed_or_none;
use super::{AppError, ControlPlane};
use crate::fleet::DirectoryEntry;

impl ControlPlane {
    /// The shedding state of `node`, or of the default node.
    ///
    /// # Errors
    ///
    /// The errors of choosing the node (`400` "specify a node", `404`, `409`
    /// revoked), `Unavailable` when the node is offline or runs no shedder.
    pub async fn shedding(&self, node: Option<&str>) -> Result<ShedStatus, AppError> {
        Ok(self.node_target(node).await?.agent.shedding().await?)
    }

    /// Replaces the policy of `node` (or of the default node), persisted by
    /// its agent and overriding its configuration until reset.
    ///
    /// # Errors
    ///
    /// `Invalid` policy, and the errors of [`Self::shedding`].
    pub async fn set_shed_policy(
        &self,
        node: Option<&str>,
        input: ShedPolicyInput,
    ) -> Result<ShedStatus, AppError> {
        let policy = input.to_policy();
        policy.validate()?;
        let node = self.node_target(node).await?;
        Ok(node.agent.set_shed_policy(policy).await?)
    }

    /// Drops the policy override of `node`: its configuration applies again.
    ///
    /// # Errors
    ///
    /// Like [`Self::shedding`].
    pub async fn reset_shed_policy(&self, node: Option<&str>) -> Result<ShedStatus, AppError> {
        Ok(self
            .node_target(node)
            .await?
            .agent
            .reset_shed_policy()
            .await?)
    }

    /// Restores every service `node` has shed, now.
    ///
    /// # Errors
    ///
    /// Like [`Self::shedding`].
    pub async fn release_all_shed(&self, node: Option<&str>) -> Result<ShedStatus, AppError> {
        Ok(self
            .node_target(node)
            .await?
            .agent
            .release_all_shed()
            .await?)
    }

    /// Pauses or resumes automatic shedding on `node`.
    ///
    /// # Errors
    ///
    /// Like [`Self::shedding`].
    pub async fn pause_shedding(
        &self,
        node: Option<&str>,
        paused: bool,
    ) -> Result<ShedStatus, AppError> {
        Ok(self
            .node_target(node)
            .await?
            .agent
            .pause_shedding(paused)
            .await?)
    }

    /// Services the agents of `nodes` have shed (a node without shedding, or
    /// unreachable, sheds nothing: the agents own this truth, `cp.db` does not
    /// track it).
    pub(super) async fn shed_ids(&self, nodes: &[DirectoryEntry]) -> HashSet<ServiceId> {
        let mut shed = HashSet::new();
        for node in nodes {
            if let Ok(status) = node.agent.shedding().await {
                shed.extend(status.state.shed.iter().map(|e| e.service.id));
            }
        }
        shed
    }

    /// Sets `shed` on `services` from the view of the nodes they are placed
    /// on.
    pub(super) async fn mark_shed(&self, services: &mut [Service]) {
        let nodes: BTreeSet<NodeId> = match self.node_views().await {
            Ok(views) => services
                .iter()
                .flat_map(|service| placed_or_none(service, &views))
                .collect(),
            Err(_) => BTreeSet::new(),
        };
        let shed = self.shed_ids(&self.reachable(&nodes)).await;
        for service in services {
            service.shed = shed.contains(&service.id);
        }
    }
}
