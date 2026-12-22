//! Priority Shedding use cases: the node's status, its policy and operator
//! actions. The agent owns shedding; the Control Plane only relays.

use std::collections::HashSet;

use zefir_agent::shedding::ShedStatus;
use zefir_domain::{Service, ServiceId};

pub use zefir_agent::node::{RecoveryInput, ShedPolicyInput, TriggerInput};

use super::{AppError, ControlPlane};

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

    /// Services the agent has shed (empty without an agent or shedding: the
    /// agent owns this truth, `cp.db` does not track it).
    pub(super) async fn shed_ids(&self) -> HashSet<ServiceId> {
        let Some(agent) = self.agent_if_any() else {
            return HashSet::new();
        };
        agent.shedding().await.map_or_else(
            |_| HashSet::new(),
            |status| status.state.shed.iter().map(|e| e.service.id).collect(),
        )
    }

    /// Sets `shed` on `services` from the agent's view.
    pub(super) async fn mark_shed(&self, services: &mut [Service]) {
        let shed = self.shed_ids().await;
        for service in services {
            service.shed = shed.contains(&service.id);
        }
    }
}
