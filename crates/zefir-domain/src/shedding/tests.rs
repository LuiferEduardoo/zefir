//! Scenario tests of the hysteresis controller with a manual clock.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use super::*;
use crate::monitor::ServiceRef;
use crate::ports::{Clock, ManualClock};
use crate::{ProjectName, ServiceId, ServiceName, Tier, Timestamp};

pub(super) fn service(name: &str) -> ServiceRef {
    ServiceRef {
        id: ServiceId::generate(),
        project: ProjectName::new("shop").unwrap(),
        name: ServiceName::new(name).unwrap(),
    }
}

pub(super) fn candidate(name: &str, tier: Tier, memory: Option<u64>) -> ShedCandidate {
    ShedCandidate {
        service: service(name),
        tier,
        memory_bytes: memory,
        running: true,
    }
}

fn mem(memory_percent: f64) -> Pressure {
    Pressure {
        memory_percent,
        cpu_percent: 10.0,
    }
}

/// A node: a clock, a controller and its candidates, with stops and restores
/// applied to the candidates' `running` flags.
struct Node {
    clock: ManualClock,
    ctl: HysteresisController,
    candidates: Vec<ShedCandidate>,
}

impl Node {
    fn new(policy: ShedPolicy) -> Self {
        let clock = ManualClock::new(Timestamp::from_millis(1_000_000));
        let ctl = HysteresisController::new(policy, clock.now());
        Self {
            clock,
            ctl,
            candidates: vec![
                candidate("db", Tier::Critical, Some(900)),
                candidate("api", Tier::Normal, Some(300)),
                candidate("web", Tier::Normal, Some(500)),
                candidate("batch", Tier::Expendable, Some(100)),
                candidate("report", Tier::Expendable, Some(800)),
            ],
        }
    }

    fn id(&self, name: &str) -> ServiceId {
        self.candidates
            .iter()
            .find(|c| c.service.name.as_str() == name)
            .unwrap()
            .service
            .id
    }

    fn observe(&mut self, pressure: Pressure) -> ShedPlan {
        let plan = self
            .ctl
            .observe(pressure, &self.candidates, self.clock.now());
        for entry in &plan.stop {
            self.set_running(entry.service.id, false);
        }
        for entry in &plan.restore {
            self.set_running(entry.service.id, true);
        }
        plan
    }

    fn set_running(&mut self, id: ServiceId, running: bool) {
        for c in &mut self.candidates {
            if c.service.id == id {
                c.running = running;
            }
        }
    }

    /// Feeds `pressure` every 5 s for `duration`; returns every non-idle plan.
    fn hold(&mut self, pressure: Pressure, duration: Duration) -> Vec<ShedPlan> {
        let mut plans = Vec::new();
        let end = self.clock.now().saturating_add(duration);
        while self.clock.now() < end {
            self.clock.advance(Duration::from_secs(5));
            let plan = self.observe(pressure);
            if !plan.is_idle() {
                plans.push(plan);
            }
        }
        plans
    }
}

fn names(entries: &[ShedEntry]) -> Vec<&str> {
    entries.iter().map(|e| e.service.name.as_str()).collect()
}

#[test]
fn sheds_tier_3_after_sustained_pressure_largest_first() {
    let mut node = Node::new(ShedPolicy::default());
    // 55 s above the trigger is not enough.
    assert_eq!(node.hold(mem(90.0), Duration::from_secs(55)), []);
    let plans = node.hold(mem(90.0), Duration::from_secs(10));
    assert_eq!(plans.len(), 1);
    let plan = &plans[0];
    assert_eq!(
        (plan.from, plan.to),
        (ShedPhase::Normal, ShedPhase::SheddingT3)
    );
    assert_eq!(names(&plan.stop), ["report", "batch"]);
    assert!(node.ctl.is_shed(node.id("report")));
    assert_eq!(
        node.ctl.snapshot().last_action.as_ref().unwrap().kind,
        ShedActionKind::Stop
    );
}

#[test]
fn a_dip_below_the_trigger_resets_the_sustain_window() {
    let mut node = Node::new(ShedPolicy::default());
    assert_eq!(node.hold(mem(90.0), Duration::from_secs(50)), []);
    assert!(node.observe(mem(80.0)).is_idle());
    assert_eq!(node.hold(mem(90.0), Duration::from_secs(55)), []);
    assert_eq!(node.hold(mem(90.0), Duration::from_secs(10)).len(), 1);
}

#[test]
fn cpu_pressure_also_sheds() {
    let mut node = Node::new(ShedPolicy::default());
    let plans = node.hold(
        Pressure {
            memory_percent: 40.0,
            cpu_percent: 99.0,
        },
        Duration::from_secs(65),
    );
    assert_eq!(plans[0].to, ShedPhase::SheddingT3);
}

#[test]
fn escalates_to_tier_2_only_after_the_cooldown_and_never_tier_1() {
    let mut node = Node::new(ShedPolicy::default());
    let plans = node.hold(mem(97.0), Duration::from_secs(65));
    assert_eq!(plans.len(), 1, "tier 3 first, even under severe pressure");
    assert_eq!(plans[0].to, ShedPhase::SheddingT3);
    let shed_at = node.clock.now();
    let plans = node.hold(mem(97.0), Duration::from_mins(3));
    assert_eq!(plans.len(), 1);
    let plan = &plans[0];
    assert_eq!(plan.to, ShedPhase::SheddingT2);
    assert_eq!(names(&plan.stop), ["web", "api"]);
    assert!(node.clock.now().duration_since(shed_at) >= Duration::from_mins(2));
    assert!(!node.ctl.is_shed(node.id("db")));
    // Nothing is left to shed: pressure keeps the controller in SheddingT2.
    assert_eq!(node.hold(mem(99.0), Duration::from_mins(10)), []);
    assert!(node.candidates[0].running);
}

#[test]
fn recovers_tier_2_first_then_tier_3_one_by_one() {
    let mut node = Node::new(ShedPolicy::default());
    node.hold(mem(97.0), Duration::from_mins(4));
    assert_eq!(node.ctl.snapshot().phase, ShedPhase::SheddingT2);

    // Calm below 65 % for 5 minutes, then one restore every 30 s.
    let plans = node.hold(mem(50.0), Duration::from_mins(5));
    assert_eq!(plans, []);
    let plans = node.hold(mem(50.0), Duration::from_mins(3));
    let restored: Vec<&str> = plans
        .iter()
        .flat_map(|p| p.restore.iter().map(|e| e.service.name.as_str()))
        .collect();
    assert_eq!(restored, ["api", "web", "batch", "report"]);
    assert_eq!(plans[0].to, ShedPhase::Recovering);
    assert!(plans.iter().all(|p| p.restore.len() <= 1));
    assert_eq!(node.ctl.snapshot().restored.len(), 4);
    assert_eq!(node.ctl.snapshot().phase, ShedPhase::Normal);
    assert!(node.candidates.iter().all(|c| c.running));
}

#[test]
fn pressure_during_recovery_halts_and_then_resheds() {
    let mut node = Node::new(ShedPolicy::default());
    node.hold(mem(97.0), Duration::from_mins(4));
    node.hold(mem(50.0), Duration::from_secs(300));
    let plans = node.hold(mem(50.0), Duration::from_secs(10));
    assert_eq!(names(&plans[0].restore), ["api"]);
    assert_eq!(node.ctl.snapshot().phase, ShedPhase::Recovering);

    // Above the recovery level (but below the trigger): restores halt.
    assert_eq!(node.hold(mem(75.0), Duration::from_mins(10)), []);
    assert_eq!(node.ctl.snapshot().shed.len(), 3);

    // Back above the tier 3 trigger: shed again (tier 2 is still partly shed).
    let plans = node.hold(mem(90.0), Duration::from_mins(2));
    assert_eq!(plans.len(), 1);
    assert_eq!(
        (plans[0].from, plans[0].to),
        (ShedPhase::Recovering, ShedPhase::SheddingT2)
    );
    assert!(plans[0].stop.is_empty(), "tier 3 is still shed");
}

#[test]
fn recovery_needs_the_cooldown_since_the_last_transition() {
    let policy = ShedPolicy {
        cooldown: Duration::from_mins(10),
        ..ShedPolicy::default()
    };
    let mut node = Node::new(policy);
    node.hold(mem(90.0), Duration::from_secs(65));
    let shed_at = node.clock.now();
    let plans = node.hold(mem(10.0), Duration::from_mins(20));
    let first = plans.iter().position(|p| !p.restore.is_empty()).unwrap();
    assert_eq!(plans[first].to, ShedPhase::Recovering);
    assert_eq!(node.ctl.snapshot().phase, ShedPhase::Normal);
    assert!(node.ctl.snapshot().since.duration_since(shed_at) >= Duration::from_mins(20));
}

#[test]
fn disabled_or_paused_controllers_do_nothing() {
    let mut node = Node::new(ShedPolicy {
        enabled: false,
        ..ShedPolicy::default()
    });
    assert_eq!(node.hold(mem(99.0), Duration::from_mins(10)), []);

    let mut node = Node::new(ShedPolicy::default());
    node.ctl.set_paused(true);
    assert_eq!(node.hold(mem(99.0), Duration::from_mins(10)), []);
    node.ctl.set_paused(false);
    // The pressure was measured while paused: acting resumes at once.
    assert_eq!(node.hold(mem(99.0), Duration::from_secs(5)).len(), 1);
}

#[test]
fn released_services_are_pinned_until_normal() {
    let mut node = Node::new(ShedPolicy::default());
    node.hold(mem(97.0), Duration::from_mins(4));
    let web = node.id("web");
    let entry = node.ctl.release(web, node.clock.now()).unwrap();
    assert_eq!(entry.tier, Tier::Normal);
    node.set_running(web, true);
    assert!(node.ctl.release(web, node.clock.now()).is_none());
    assert_eq!(node.ctl.snapshot().pinned, [web]);
    // A re-shed during recovery leaves the pinned service alone, and so does
    // escalation.
    node.hold(mem(50.0), Duration::from_mins(6));
    let plans = node.hold(mem(97.0), Duration::from_mins(10));
    assert!(
        plans
            .iter()
            .all(|p| p.stop.iter().all(|e| e.service.id != web))
    );
    // Back to Normal: the pin is cleared.
    node.hold(mem(10.0), Duration::from_mins(30));
    assert_eq!(node.ctl.snapshot().phase, ShedPhase::Normal);
    assert_eq!(node.ctl.snapshot().pinned, []);
}

#[test]
fn release_all_restores_everything_and_restarts_the_cooldown() {
    let mut node = Node::new(ShedPolicy::default());
    node.hold(mem(97.0), Duration::from_mins(4));
    let plan = node.ctl.release_all(node.clock.now());
    assert_eq!(
        (plan.from, plan.to),
        (ShedPhase::SheddingT2, ShedPhase::Normal)
    );
    assert_eq!(names(&plan.restore), ["api", "web", "batch", "report"]);
    assert_eq!(node.ctl.snapshot().shed, []);
    assert_eq!(
        node.ctl.snapshot().last_action.as_ref().unwrap().kind,
        ShedActionKind::Release
    );
    for e in &plan.restore {
        node.set_running(e.service.id, true);
    }
    // Pressure persists: shedding needs a full sustain and the cooldown again.
    let released_at = node.clock.now();
    let plans = node.hold(mem(97.0), Duration::from_mins(5));
    let reshed = plans.first().unwrap();
    assert_eq!(reshed.to, ShedPhase::SheddingT3);
    assert!(node.ctl.snapshot().since.duration_since(released_at) >= Duration::from_mins(2));
}

#[test]
fn failures_are_reported_back() {
    let mut node = Node::new(ShedPolicy::default());
    let plans = node.hold(mem(90.0), Duration::from_secs(65));
    let report = node.id("report");
    node.ctl.stop_failed(report);
    assert!(!node.ctl.is_shed(report));
    assert_eq!(plans[0].stop.len(), 2);

    let plans = node.hold(mem(10.0), Duration::from_mins(8));
    let entry = plans[0].restore[0].clone();
    node.ctl.restore_failed(entry.clone());
    assert!(node.ctl.is_shed(entry.service.id));
    node.ctl.forget(entry.service.id);
    assert!(!node.ctl.is_shed(entry.service.id));
}

#[test]
fn phases_round_trip_through_strings() {
    for phase in ShedPhase::ALL {
        assert_eq!(phase.as_str().parse::<ShedPhase>().unwrap(), phase);
    }
    assert!("panic".parse::<ShedPhase>().is_err());
    for kind in [
        ShedActionKind::Stop,
        ShedActionKind::Restore,
        ShedActionKind::Release,
    ] {
        assert_eq!(kind.as_str().parse::<ShedActionKind>().unwrap(), kind);
    }
}

#[test]
fn resumes_from_a_snapshot_without_acting_immediately() {
    let mut node = Node::new(ShedPolicy::default());
    node.hold(mem(90.0), Duration::from_secs(65));
    let snapshot = node.ctl.snapshot().clone();
    let mut resumed = HysteresisController::resume(ShedPolicy::default(), snapshot.clone());
    assert_eq!(resumed.snapshot(), &snapshot);
    // Calm must be measured again after a restart.
    node.clock.advance(Duration::from_mins(10));
    let plan = resumed.observe(mem(10.0), &node.candidates, node.clock.now());
    assert!(plan.is_idle());
}
