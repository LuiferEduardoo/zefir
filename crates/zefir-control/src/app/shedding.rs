//! Priority Shedding use cases: the node's status, its policy and operator
//! actions. The agent owns shedding; the Control Plane only relays.

use std::collections::HashSet;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use zefir_agent::shedding::ShedStatus;
use zefir_domain::shedding::{RecoveryRule, ShedPolicy, ShedTrigger};
use zefir_domain::{Service, ServiceId};

use super::{AppError, ControlPlane};

/// A shedding trigger, as configured (`[shedding.expendable]`,
/// `[shedding.normal]`) and exchanged with the API.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TriggerInput {
    /// Memory usage above which the tier is stopped, percent.
    pub memory_percent: f64,
    /// CPU usage above which the tier is stopped, percent (`100` disables).
    pub cpu_percent: f64,
    /// How long the pressure must last, seconds.
    pub sustain_secs: u64,
}

impl From<ShedTrigger> for TriggerInput {
    fn from(t: ShedTrigger) -> Self {
        Self {
            memory_percent: t.memory_percent,
            cpu_percent: t.cpu_percent,
            sustain_secs: t.sustain.as_secs(),
        }
    }
}

impl From<TriggerInput> for ShedTrigger {
    fn from(t: TriggerInput) -> Self {
        Self {
            memory_percent: t.memory_percent,
            cpu_percent: t.cpu_percent,
            sustain: Duration::from_secs(t.sustain_secs),
        }
    }
}

/// The recovery rule, as configured (`[shedding.recovery]`) and exchanged with
/// the API.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryInput {
    /// Memory usage below which the node is calm, percent.
    pub memory_percent: f64,
    /// CPU usage below which the node is calm, percent.
    pub cpu_percent: f64,
    /// How long the calm must last, seconds.
    pub sustain_secs: u64,
}

/// A shedding policy: the `[shedding]` configuration section and the body of
/// `PUT /api/v1/shedding/policy`. Absent fields take their defaults.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ShedPolicyInput {
    /// Shedding acts (it always measures).
    pub enabled: bool,
    /// When to stop tier 3 (expendable) services.
    pub expendable: TriggerInput,
    /// When to stop tier 2 (normal) services.
    pub normal: TriggerInput,
    /// When to restore services.
    pub recovery: RecoveryInput,
    /// Minimum time between two state changes, seconds.
    pub cooldown_secs: u64,
    /// Minimum time between two restores, seconds.
    pub stagger_secs: u64,
}

impl Default for ShedPolicyInput {
    fn default() -> Self {
        ShedPolicy::default().into()
    }
}

impl From<ShedPolicy> for ShedPolicyInput {
    fn from(p: ShedPolicy) -> Self {
        Self {
            enabled: p.enabled,
            expendable: p.expendable.into(),
            normal: p.normal.into(),
            recovery: RecoveryInput {
                memory_percent: p.recovery.memory_percent,
                cpu_percent: p.recovery.cpu_percent,
                sustain_secs: p.recovery.sustain.as_secs(),
            },
            cooldown_secs: p.cooldown.as_secs(),
            stagger_secs: p.stagger.as_secs(),
        }
    }
}

impl ShedPolicyInput {
    /// The domain policy (not validated; see [`ShedPolicy::validate`]).
    #[must_use]
    pub fn to_policy(&self) -> ShedPolicy {
        ShedPolicy {
            enabled: self.enabled,
            expendable: self.expendable.into(),
            normal: self.normal.into(),
            recovery: RecoveryRule {
                memory_percent: self.recovery.memory_percent,
                cpu_percent: self.recovery.cpu_percent,
                sustain: Duration::from_secs(self.recovery.sustain_secs),
            },
            cooldown: Duration::from_secs(self.cooldown_secs),
            stagger: Duration::from_secs(self.stagger_secs),
        }
    }
}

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
        let Some(agent) = self.agent.clone() else {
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn policy_input_round_trips_and_defaults() {
        let input = ShedPolicyInput::default();
        assert_eq!(input.to_policy(), ShedPolicy::default());
        let parsed: ShedPolicyInput =
            serde_json::from_str(r#"{"enabled": false, "cooldown_secs": 300}"#).unwrap();
        assert!(!parsed.enabled);
        assert_eq!(parsed.cooldown_secs, 300);
        assert_eq!(parsed.expendable, input.expendable);
        assert!(serde_json::from_str::<ShedPolicyInput>(r#"{"bogus": 1}"#).is_err());
    }
}
