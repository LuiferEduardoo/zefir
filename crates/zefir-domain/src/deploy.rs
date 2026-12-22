//! The blue-green deploy state machine.
//!
//! ```text
//! Queued → Pulling → [Migrating] → StartingCandidate → Probing → CuttingOver → Draining → Succeeded
//!    └─────────┴───────────┴──────────────┴───────────────┴───────────┴──→ RollingBack → Failed
//! ```
//!
//! - Every step before `Draining` may fail, which leads to `RollingBack` and then
//!   `Failed`. Rolling back removes the candidate and points the route back to the
//!   previous container, which was never touched.
//! - Once traffic is cut over (`Draining`), the new release is live: draining the old
//!   container can only end in `Succeeded` (a failed drain is reported, not rolled
//!   back).
//! - `Migrating` is entered only when the service defines a migration command.
//!
//! The machine is pure. The deployer persists every transition, so a crashed agent
//! can find in-flight deployments and clean them up.

use thiserror::Error;

use crate::{Deployment, DeploymentStatus, Timestamp};

/// A transition the state machine does not allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
#[error("invalid deployment transition {from} → {to}")]
pub struct InvalidTransition {
    /// Current state.
    pub from: DeploymentStatus,
    /// Requested state.
    pub to: DeploymentStatus,
}

impl DeploymentStatus {
    /// Returns `true` if the general transition table allows `self → next`.
    ///
    /// Whether `Migrating` is part of a particular deployment is decided by
    /// [`DeployMachine`].
    #[must_use]
    pub const fn can_transition_to(self, next: Self) -> bool {
        use DeploymentStatus as S;
        matches!(
            (self, next),
            (S::Queued, S::Pulling)
                | (S::Pulling, S::Migrating | S::StartingCandidate)
                | (S::Migrating, S::StartingCandidate)
                | (S::StartingCandidate, S::Probing)
                | (S::Probing, S::CuttingOver)
                | (S::CuttingOver, S::Draining)
                | (S::Draining, S::Succeeded)
                | (
                    S::Queued
                        | S::Pulling
                        | S::Migrating
                        | S::StartingCandidate
                        | S::Probing
                        | S::CuttingOver,
                    S::RollingBack
                )
                | (S::RollingBack, S::Failed)
        )
    }

    /// Returns `true` while a deployment holds its service's deploy lock.
    #[must_use]
    pub const fn is_active(self) -> bool {
        !self.is_terminal()
    }

    /// Returns `true` once traffic has been switched to the new release.
    #[must_use]
    pub const fn is_cut_over(self) -> bool {
        matches!(self, Self::Draining | Self::Succeeded)
    }
}

/// Drives one deployment through its states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeployMachine {
    status: DeploymentStatus,
    migrate: bool,
}

impl DeployMachine {
    /// A new machine in `Queued`. `migrate` selects whether `Migrating` is visited.
    #[must_use]
    pub const fn new(migrate: bool) -> Self {
        Self {
            status: DeploymentStatus::Queued,
            migrate,
        }
    }

    /// Resumes a machine from a persisted state.
    #[must_use]
    pub const fn resume(status: DeploymentStatus, migrate: bool) -> Self {
        Self { status, migrate }
    }

    /// The current state.
    #[must_use]
    pub const fn status(&self) -> DeploymentStatus {
        self.status
    }

    /// The next state on the success path, or `None` from `RollingBack` and
    /// terminal states.
    #[must_use]
    pub const fn next_on_success(&self) -> Option<DeploymentStatus> {
        use DeploymentStatus as S;
        match self.status {
            S::Queued => Some(S::Pulling),
            S::Pulling if self.migrate => Some(S::Migrating),
            S::Pulling | S::Migrating => Some(S::StartingCandidate),
            S::StartingCandidate => Some(S::Probing),
            S::Probing => Some(S::CuttingOver),
            S::CuttingOver => Some(S::Draining),
            S::Draining => Some(S::Succeeded),
            S::RollingBack | S::Succeeded | S::Failed => None,
        }
    }

    /// Moves to the next state of the success path.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidTransition`] from `RollingBack` and terminal states.
    pub fn advance(&mut self) -> Result<DeploymentStatus, InvalidTransition> {
        let next = self.next_on_success().ok_or(InvalidTransition {
            from: self.status,
            to: DeploymentStatus::Succeeded,
        })?;
        self.transition(next)
    }

    /// Records a failure: moves to `RollingBack`.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidTransition`] once traffic was cut over (`Draining`), while
    /// already rolling back, and from terminal states.
    pub fn fail(&mut self) -> Result<DeploymentStatus, InvalidTransition> {
        self.transition(DeploymentStatus::RollingBack)
    }

    /// Moves to an explicit state, enforcing the transition table and the migration
    /// flag.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidTransition`] if the move is not allowed.
    pub fn transition(
        &mut self,
        to: DeploymentStatus,
    ) -> Result<DeploymentStatus, InvalidTransition> {
        use DeploymentStatus as S;
        let skips_required_migration =
            self.migrate && self.status == S::Pulling && to == S::StartingCandidate;
        let migrates_without_command = !self.migrate && to == S::Migrating;
        if !self.status.can_transition_to(to)
            || skips_required_migration
            || migrates_without_command
        {
            return Err(InvalidTransition {
                from: self.status,
                to,
            });
        }
        self.status = to;
        Ok(to)
    }
}

impl Deployment {
    /// Applies a transition to this deployment, stamping `finished_at` when it
    /// reaches a terminal state and recording `error` on failure.
    ///
    /// # Errors
    ///
    /// Returns [`InvalidTransition`] if the general transition table forbids it.
    pub fn transition(
        &mut self,
        to: DeploymentStatus,
        at: Timestamp,
        error: Option<String>,
    ) -> Result<(), InvalidTransition> {
        if !self.status.can_transition_to(to) {
            return Err(InvalidTransition {
                from: self.status,
                to,
            });
        }
        self.status = to;
        if error.is_some() {
            self.error = error;
        }
        if to.is_terminal() {
            self.finished_at = Some(at);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DeployTrigger, DeploymentId, ReleaseId, ServiceId};
    use DeploymentStatus as S;

    /// The complete set of allowed `(from, to)` pairs.
    const ALLOWED: &[(DeploymentStatus, DeploymentStatus)] = &[
        (S::Queued, S::Pulling),
        (S::Pulling, S::Migrating),
        (S::Pulling, S::StartingCandidate),
        (S::Migrating, S::StartingCandidate),
        (S::StartingCandidate, S::Probing),
        (S::Probing, S::CuttingOver),
        (S::CuttingOver, S::Draining),
        (S::Draining, S::Succeeded),
        (S::Queued, S::RollingBack),
        (S::Pulling, S::RollingBack),
        (S::Migrating, S::RollingBack),
        (S::StartingCandidate, S::RollingBack),
        (S::Probing, S::RollingBack),
        (S::CuttingOver, S::RollingBack),
        (S::RollingBack, S::Failed),
    ];

    #[test]
    fn transition_table_is_exactly_the_documented_one() {
        for from in DeploymentStatus::ALL {
            for to in DeploymentStatus::ALL {
                assert_eq!(
                    from.can_transition_to(to),
                    ALLOWED.contains(&(from, to)),
                    "{from} → {to}"
                );
            }
        }
    }

    #[test]
    fn terminal_states_have_no_exit() {
        for from in [S::Succeeded, S::Failed] {
            assert!(
                DeploymentStatus::ALL
                    .iter()
                    .all(|&to| !from.can_transition_to(to))
            );
        }
    }

    fn walk(migrate: bool) -> Vec<DeploymentStatus> {
        let mut machine = DeployMachine::new(migrate);
        let mut path = vec![machine.status()];
        while machine.next_on_success().is_some() {
            path.push(machine.advance().unwrap());
        }
        path
    }

    #[test]
    fn success_path_without_migration() {
        assert_eq!(
            walk(false),
            [
                S::Queued,
                S::Pulling,
                S::StartingCandidate,
                S::Probing,
                S::CuttingOver,
                S::Draining,
                S::Succeeded
            ]
        );
    }

    #[test]
    fn success_path_with_migration() {
        assert_eq!(
            walk(true),
            [
                S::Queued,
                S::Pulling,
                S::Migrating,
                S::StartingCandidate,
                S::Probing,
                S::CuttingOver,
                S::Draining,
                S::Succeeded
            ]
        );
    }

    #[test]
    fn every_pre_cutover_state_can_fail_and_roll_back() {
        for status in [
            S::Queued,
            S::Pulling,
            S::Migrating,
            S::StartingCandidate,
            S::Probing,
            S::CuttingOver,
        ] {
            let mut machine = DeployMachine::resume(status, true);
            assert_eq!(machine.fail(), Ok(S::RollingBack), "{status}");
            assert_eq!(machine.transition(S::Failed), Ok(S::Failed));
            assert!(machine.status().is_terminal());
        }
    }

    #[test]
    fn cannot_fail_after_cutover_or_twice() {
        for status in [S::Draining, S::Succeeded, S::Failed, S::RollingBack] {
            let mut machine = DeployMachine::resume(status, false);
            assert_eq!(
                machine.fail(),
                Err(InvalidTransition {
                    from: status,
                    to: S::RollingBack
                })
            );
            assert_eq!(machine.status(), status, "a rejected transition is a no-op");
        }
    }

    #[test]
    fn migration_flag_is_enforced() {
        let mut with = DeployMachine::resume(S::Pulling, true);
        assert!(with.transition(S::StartingCandidate).is_err());
        assert_eq!(with.advance(), Ok(S::Migrating));

        let mut without = DeployMachine::resume(S::Pulling, false);
        assert!(without.transition(S::Migrating).is_err());
        assert_eq!(without.advance(), Ok(S::StartingCandidate));
    }

    #[test]
    fn cannot_skip_steps_or_go_backwards() {
        let mut machine = DeployMachine::new(false);
        assert!(machine.transition(S::Probing).is_err());
        assert!(machine.transition(S::Succeeded).is_err());
        machine.advance().unwrap();
        assert!(machine.transition(S::Queued).is_err());
        assert!(machine.transition(S::CuttingOver).is_err());
    }

    #[test]
    fn advance_stops_at_rolling_back_and_terminal_states() {
        for status in [S::RollingBack, S::Succeeded, S::Failed] {
            let mut machine = DeployMachine::resume(status, false);
            assert_eq!(machine.next_on_success(), None);
            assert!(machine.advance().is_err());
        }
    }

    #[test]
    fn state_predicates() {
        assert!(S::Queued.is_active() && !S::Failed.is_active());
        assert!(S::Draining.is_cut_over() && S::Succeeded.is_cut_over());
        assert!(!S::CuttingOver.is_cut_over());
    }

    fn deployment() -> Deployment {
        Deployment {
            id: DeploymentId::generate(),
            service_id: ServiceId::generate(),
            release_id: ReleaseId::generate(),
            node_id: None,
            rollout_id: None,
            status: S::Queued,
            trigger: DeployTrigger::Webhook,
            started_at: Timestamp::EPOCH,
            finished_at: None,
            error: None,
        }
    }

    #[test]
    fn deployment_records_finish_time_and_error() {
        let mut deploy = deployment();
        deploy
            .transition(S::Pulling, Timestamp::from_millis(1), None)
            .unwrap();
        assert_eq!(deploy.finished_at, None);
        deploy
            .transition(
                S::RollingBack,
                Timestamp::from_millis(2),
                Some("pull failed".into()),
            )
            .unwrap();
        deploy
            .transition(S::Failed, Timestamp::from_millis(3), None)
            .unwrap();
        assert_eq!(deploy.finished_at, Some(Timestamp::from_millis(3)));
        assert_eq!(deploy.error.as_deref(), Some("pull failed"));
        assert!(
            deploy
                .transition(S::Queued, Timestamp::from_millis(4), None)
                .is_err()
        );
    }
}
