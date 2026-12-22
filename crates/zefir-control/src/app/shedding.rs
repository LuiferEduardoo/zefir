//! Priority Shedding use cases: the node's status, its policy and operator
//! actions. The agent owns shedding; the Control Plane only relays.

use std::collections::{BTreeSet, HashSet};

use zefir_agent::shedding::ShedStatus;
use zefir_domain::{NodeId, Service, ServiceId};

pub use zefir_agent::node::{RecoveryInput, ShedPolicyInput, TriggerInput};

use super::placement::placed_or_none;
use super::{AppError, ControlPlane};
use crate::fleet::DirectoryEntry;

impl ControlPlane {
    /// The node's shedding state.
    ///
    /// # Errors
    ///
    /// `Unavailable` without an agent or when shedding is not running.
    pub async fn shedding(&self) -> Result<ShedStatus, AppError> {
        Ok(self.agent()?.shedding().await?)
    }

    /// Replaces the node's policy (persisted by the agent, overriding the
    /// configuration until reset).
    ///
    /// # Errors
    ///
    /// `Invalid` policy, `Unavailable`.
    pub async fn set_shed_policy(&self, input: ShedPolicyInput) -> Result<ShedStatus, AppError> {
        let policy = input.to_policy();
        policy.validate()?;
        Ok(self.agent()?.set_shed_policy(policy).await?)
    }

    /// Drops the policy override: the configuration applies again.
    ///
    /// # Errors
    ///
    /// `Unavailable`.
    pub async fn reset_shed_policy(&self) -> Result<ShedStatus, AppError> {
        Ok(self.agent()?.reset_shed_policy().await?)
    }

    /// Restores every shed service now.
    ///
    /// # Errors
    ///
    /// `Unavailable`.
    pub async fn release_all_shed(&self) -> Result<ShedStatus, AppError> {
        Ok(self.agent()?.release_all_shed().await?)
    }

    /// Pauses or resumes automatic shedding.
    ///
    /// # Errors
    ///
    /// `Unavailable`.
    pub async fn pause_shedding(&self, paused: bool) -> Result<ShedStatus, AppError> {
        Ok(self.agent()?.pause_shedding(paused).await?)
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
