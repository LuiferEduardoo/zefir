//! The hysteresis state machine that decides which services to stop and restore.

use std::fmt;
use std::str::FromStr;

use super::{Pressure, ShedPolicy};
use crate::monitor::ServiceRef;
use crate::{ServiceId, Tier, Timestamp, ValidationError};

/// Where the controller stands.
///
/// ```text
/// Normal ──T3 trigger──▶ SheddingT3 ──T2 trigger──▶ SheddingT2
///   ▲                        │                          │
///   │                        └──────calm──────┐ ┌───calm┘
///   └──all restored── Recovering ◀────────────┘ │
///                        └──T3 trigger (halt)──▶ SheddingT3/T2
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ShedPhase {
    /// Nothing is shed because of pressure.
    #[default]
    Normal,
    /// Tier 3 (expendable) services are stopped.
    SheddingT3,
    /// Tier 3 and tier 2 (normal) services are stopped.
    SheddingT2,
    /// Shed services are being restored, one per step.
    Recovering,
}

impl ShedPhase {
    /// Every phase.
    pub const ALL: [Self; 4] = [
        Self::Normal,
        Self::SheddingT3,
        Self::SheddingT2,
        Self::Recovering,
    ];

    /// Stable string form, used for persistence and the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::SheddingT3 => "shedding_t3",
            Self::SheddingT2 => "shedding_t2",
            Self::Recovering => "recovering",
        }
    }
}

impl fmt::Display for ShedPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for ShedPhase {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|p| p.as_str() == s)
            .ok_or_else(|| {
                ValidationError::new(
                    "shed phase",
                    s,
                    "expected normal, shedding_t3, shedding_t2 or recovering",
                )
            })
    }
}

/// A service the controller may stop, as observed by the agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShedCandidate {
    /// The service.
    pub service: ServiceRef,
    /// Its tier.
    pub tier: Tier,
    /// Memory used by its live container, when known (larger goes first).
    pub memory_bytes: Option<u64>,
    /// `true` if it runs now (desired running, deployed, not shed, not being
    /// deployed). Only running services are stopped.
    pub running: bool,
}

/// A service stopped by shedding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShedEntry {
    /// The service.
    pub service: ServiceRef,
    /// Its tier when it was shed.
    pub tier: Tier,
    /// When it was shed.
    pub since: Timestamp,
}

/// What an action did.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ShedActionKind {
    /// Services were stopped.
    Stop,
    /// A service was restored by the controller.
    Restore,
    /// Services were restored by an operator (`release-all`, manual start).
    Release,
}

impl ShedActionKind {
    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stop => "stop",
            Self::Restore => "restore",
            Self::Release => "release",
        }
    }
}

impl FromStr for ShedActionKind {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        [Self::Stop, Self::Restore, Self::Release]
            .into_iter()
            .find(|k| k.as_str() == s)
            .ok_or_else(|| {
                ValidationError::new("shed action", s, "expected stop, restore or release")
            })
    }
}

/// The last thing the controller (or an operator) did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShedAction {
    /// What.
    pub kind: ShedActionKind,
    /// To which services.
    pub services: Vec<ServiceRef>,
    /// When.
    pub at: Timestamp,
}

/// The persistent state of a [`HysteresisController`] (pressure trackers are not
/// persisted: after a restart, sustained pressure is measured again).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShedSnapshot {
    /// Current phase.
    pub phase: ShedPhase,
    /// When the phase began.
    pub since: Timestamp,
    /// When the phase last changed (the cooldown runs from here).
    pub last_transition: Option<Timestamp>,
    /// The last action.
    pub last_action: Option<ShedAction>,
    /// Shed services, in the order they were stopped.
    pub shed: Vec<ShedEntry>,
    /// Services restored by the controller since the cycle began.
    pub restored: Vec<ServiceRef>,
    /// Services an operator started while shed: never stopped again until the
    /// controller is back to `Normal`.
    pub pinned: Vec<ServiceId>,
    /// Automatic actions are paused by an operator.
    pub paused: bool,
}

impl ShedSnapshot {
    /// The state of a node that never shed anything.
    #[must_use]
    pub fn initial(now: Timestamp) -> Self {
        Self {
            phase: ShedPhase::Normal,
            since: now,
            last_transition: None,
            last_action: None,
            shed: Vec::new(),
            restored: Vec::new(),
            pinned: Vec::new(),
            paused: false,
        }
    }

    /// `true` if `service` is shed.
    #[must_use]
    pub fn is_shed(&self, service: ServiceId) -> bool {
        self.shed.iter().any(|e| e.service.id == service)
    }
}

/// What to do after an observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShedPlan {
    /// Phase before.
    pub from: ShedPhase,
    /// Phase after.
    pub to: ShedPhase,
    /// Services to stop, in order (already recorded as shed).
    pub stop: Vec<ShedEntry>,
    /// Services to start again, in order (already removed from the shed list).
    pub restore: Vec<ShedEntry>,
}

impl ShedPlan {
    fn idle(phase: ShedPhase) -> Self {
        Self {
            from: phase,
            to: phase,
            stop: Vec::new(),
            restore: Vec::new(),
        }
    }

    /// `true` if the phase changed.
    #[must_use]
    pub fn transitioned(&self) -> bool {
        self.from != self.to
    }

    /// `true` if there is nothing to do and the phase did not change.
    #[must_use]
    pub fn is_idle(&self) -> bool {
        !self.transitioned() && self.stop.is_empty() && self.restore.is_empty()
    }
}

/// Priority Shedding's decision core: a pure state machine fed with host
/// [`Pressure`] samples, the node's [`ShedCandidate`]s and the current time.
///
/// Rules (all thresholds from [`ShedPolicy`]):
///
/// - **Normal → `SheddingT3`**: tier 3 trigger sustained → stop every running
///   tier 3 service.
/// - **`SheddingT3` → `SheddingT2`**: tier 2 trigger sustained → stop every
///   running tier 2 service.
/// - **Shedding → Recovering**: recovery calm sustained → restore one service.
/// - **Recovering**: while calm stays sustained, restore one service per
///   `stagger` (tier 2 first, then tier 3, the last stopped first). Any pressure
///   above the recovery level halts restores until calm is sustained again; the
///   tier 3 trigger sustained re-sheds. When nothing is shed → **Normal**.
/// - Every phase change is at least `cooldown` after the previous one, so the
///   controller cannot flap; tier 1 (critical) services are never stopped;
///   pinned services (started by an operator) are not stopped again until
///   Normal.
#[derive(Debug, Clone, PartialEq)]
pub struct HysteresisController {
    policy: ShedPolicy,
    state: ShedSnapshot,
    t3_since: Option<Timestamp>,
    t2_since: Option<Timestamp>,
    calm_since: Option<Timestamp>,
}

fn sustained(since: Option<Timestamp>, now: Timestamp, need: std::time::Duration) -> bool {
    since.is_some_and(|s| now.duration_since(s) >= need)
}

impl HysteresisController {
    /// A controller in `Normal`.
    #[must_use]
    pub fn new(policy: ShedPolicy, now: Timestamp) -> Self {
        Self::resume(policy, ShedSnapshot::initial(now))
    }

    /// A controller resuming a persisted state.
    #[must_use]
    pub fn resume(policy: ShedPolicy, state: ShedSnapshot) -> Self {
        Self {
            policy,
            state,
            t3_since: None,
            t2_since: None,
            calm_since: None,
        }
    }

    /// The policy in use.
    #[must_use]
    pub fn policy(&self) -> &ShedPolicy {
        &self.policy
    }

    /// Replaces the policy; the state and the pressure trackers are kept.
    pub fn set_policy(&mut self, policy: ShedPolicy) {
        self.policy = policy;
    }

    /// The persistent state.
    #[must_use]
    pub fn snapshot(&self) -> &ShedSnapshot {
        &self.state
    }

    /// `true` if `service` is shed.
    #[must_use]
    pub fn is_shed(&self, service: ServiceId) -> bool {
        self.state.is_shed(service)
    }

    /// Pauses or resumes automatic actions (pressure is still measured).
    pub fn set_paused(&mut self, paused: bool) {
        self.state.paused = paused;
    }

    /// Feeds one pressure sample observed at `now` and returns what to do. The
    /// plan is already applied to the state: execute it, then report failures
    /// with [`Self::stop_failed`] and [`Self::restore_failed`].
    pub fn observe(
        &mut self,
        pressure: Pressure,
        candidates: &[ShedCandidate],
        now: Timestamp,
    ) -> ShedPlan {
        let track = |since: Option<Timestamp>, active: bool| {
            if active { since.or(Some(now)) } else { None }
        };
        self.t3_since = track(self.t3_since, self.policy.expendable.exceeded_by(pressure));
        self.t2_since = track(self.t2_since, self.policy.normal.exceeded_by(pressure));
        self.calm_since = track(self.calm_since, self.policy.recovery.satisfied_by(pressure));

        let mut plan = ShedPlan::idle(self.state.phase);
        if !self.policy.enabled || self.state.paused {
            return plan;
        }
        let cooled = self
            .state
            .last_transition
            .is_none_or(|t| now.duration_since(t) >= self.policy.cooldown);
        let t3 = sustained(self.t3_since, now, self.policy.expendable.sustain);
        let t2 = sustained(self.t2_since, now, self.policy.normal.sustain);
        let calm = sustained(self.calm_since, now, self.policy.recovery.sustain);

        match self.state.phase {
            ShedPhase::Normal => {
                if t3 && cooled {
                    self.state.restored.clear();
                    self.transition(&mut plan, ShedPhase::SheddingT3, now);
                    self.stop(&mut plan, candidates, &[Tier::Expendable], now);
                }
            }
            ShedPhase::SheddingT3 => {
                if t2 && cooled {
                    self.transition(&mut plan, ShedPhase::SheddingT2, now);
                    self.stop(
                        &mut plan,
                        candidates,
                        &[Tier::Expendable, Tier::Normal],
                        now,
                    );
                } else if calm && cooled {
                    self.transition(&mut plan, ShedPhase::Recovering, now);
                    self.restore_step(&mut plan, now);
                }
            }
            ShedPhase::SheddingT2 => {
                if calm && cooled {
                    self.transition(&mut plan, ShedPhase::Recovering, now);
                    self.restore_step(&mut plan, now);
                }
            }
            ShedPhase::Recovering => {
                if t3 && cooled {
                    // Pressure is back: halt recovery and shed again.
                    let still_t2 = self.state.shed.iter().any(|e| e.tier == Tier::Normal);
                    let to = if still_t2 {
                        ShedPhase::SheddingT2
                    } else {
                        ShedPhase::SheddingT3
                    };
                    self.transition(&mut plan, to, now);
                    self.stop(&mut plan, candidates, &[Tier::Expendable], now);
                } else if calm {
                    if self.state.shed.is_empty() {
                        if cooled {
                            self.state.pinned.clear();
                            self.transition(&mut plan, ShedPhase::Normal, now);
                        }
                    } else {
                        self.restore_step(&mut plan, now);
                    }
                }
            }
        }
        plan
    }

    fn transition(&mut self, plan: &mut ShedPlan, to: ShedPhase, now: Timestamp) {
        self.state.phase = to;
        self.state.since = now;
        self.state.last_transition = Some(now);
        plan.to = to;
    }

    /// Stops every running, unpinned candidate of `tiers` (never tier 1): largest
    /// memory first, then by name.
    fn stop(
        &mut self,
        plan: &mut ShedPlan,
        candidates: &[ShedCandidate],
        tiers: &[Tier],
        now: Timestamp,
    ) {
        let mut chosen: Vec<&ShedCandidate> = candidates
            .iter()
            .filter(|c| {
                c.running
                    && c.tier.is_sheddable()
                    && tiers.contains(&c.tier)
                    && !self.state.pinned.contains(&c.service.id)
                    && !self.state.is_shed(c.service.id)
            })
            .collect();
        chosen.sort_by(|a, b| {
            b.memory_bytes
                .cmp(&a.memory_bytes)
                .then_with(|| a.service.to_string().cmp(&b.service.to_string()))
                .then_with(|| a.service.id.cmp(&b.service.id))
        });
        chosen.dedup_by_key(|c| c.service.id);
        if chosen.is_empty() {
            return;
        }
        for c in chosen {
            let entry = ShedEntry {
                service: c.service.clone(),
                tier: c.tier,
                since: now,
            };
            self.state.shed.push(entry.clone());
            plan.stop.push(entry);
        }
        self.state.last_action = Some(ShedAction {
            kind: ShedActionKind::Stop,
            services: plan.stop.iter().map(|e| e.service.clone()).collect(),
            at: now,
        });
    }

    /// Restores the next service if the stagger elapsed: tier 2 before tier 3,
    /// the last stopped first.
    fn restore_step(&mut self, plan: &mut ShedPlan, now: Timestamp) {
        let staggered = self
            .state
            .last_action
            .as_ref()
            .is_none_or(|a| now.duration_since(a.at) >= self.policy.stagger);
        if !staggered {
            return;
        }
        let next = self
            .state
            .shed
            .iter()
            .rposition(|e| e.tier == Tier::Normal)
            .or_else(|| self.state.shed.len().checked_sub(1));
        let Some(index) = next else {
            return;
        };
        let entry = self.state.shed.remove(index);
        self.state.restored.push(entry.service.clone());
        self.state.last_action = Some(ShedAction {
            kind: ShedActionKind::Restore,
            services: vec![entry.service.clone()],
            at: now,
        });
        plan.restore.push(entry);
    }

    /// A planned stop failed: the service keeps running and is no longer shed.
    pub fn stop_failed(&mut self, service: ServiceId) {
        self.state.shed.retain(|e| e.service.id != service);
    }

    /// A planned restore failed: the service is shed again and retried at the
    /// next step.
    pub fn restore_failed(&mut self, entry: ShedEntry) {
        self.state.restored.retain(|s| s.id != entry.service.id);
        if !self.state.is_shed(entry.service.id) {
            self.state.shed.push(entry);
        }
    }

    /// Forgets a shed service that no longer needs restoring (deleted, or
    /// stopped by its operator).
    pub fn forget(&mut self, service: ServiceId) {
        self.state.shed.retain(|e| e.service.id != service);
    }

    /// An operator started a shed service: it leaves the shed list and is pinned
    /// (never stopped again) until the controller is back to Normal. Returns its
    /// entry, or `None` if it was not shed.
    pub fn release(&mut self, service: ServiceId, now: Timestamp) -> Option<ShedEntry> {
        let index = self
            .state
            .shed
            .iter()
            .position(|e| e.service.id == service)?;
        let entry = self.state.shed.remove(index);
        if !self.state.pinned.contains(&service) {
            self.state.pinned.push(service);
        }
        self.state.last_action = Some(ShedAction {
            kind: ShedActionKind::Release,
            services: vec![entry.service.clone()],
            at: now,
        });
        Some(entry)
    }

    /// An operator restores everything now: every shed service is released (tier
    /// 2 first, then tier 3, the last stopped first) and the controller returns to
    /// Normal. The cooldown restarts, so shedding cannot resume right away.
    pub fn release_all(&mut self, now: Timestamp) -> ShedPlan {
        let mut plan = ShedPlan::idle(self.state.phase);
        let mut order: Vec<ShedEntry> = std::mem::take(&mut self.state.shed);
        order.reverse();
        order.sort_by_key(|e| e.tier != Tier::Normal);
        if !order.is_empty() {
            self.state.last_action = Some(ShedAction {
                kind: ShedActionKind::Release,
                services: order.iter().map(|e| e.service.clone()).collect(),
                at: now,
            });
        }
        self.state
            .restored
            .extend(order.iter().map(|e| e.service.clone()));
        plan.restore = order;
        self.state.pinned.clear();
        if self.state.phase != ShedPhase::Normal {
            self.transition(&mut plan, ShedPhase::Normal, now);
        }
        self.t3_since = None;
        self.t2_since = None;
        self.calm_since = None;
        plan
    }
}
