//! Property tests of the hysteresis controller under arbitrary sample sequences.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;
use std::time::Duration;

use proptest::prelude::*;

use super::tests::candidate;
use super::*;
use crate::{ServiceId, Tier, Timestamp};

/// One observation: time since the previous one and the pressure.
#[derive(Debug, Clone, Copy)]
struct Step {
    gap_secs: u64,
    memory: f64,
    cpu: f64,
}

fn step() -> impl Strategy<Value = Step> {
    (1_u64..=90, 0.0_f64..=100.0, 0.0_f64..=100.0).prop_map(|(gap_secs, memory, cpu)| Step {
        gap_secs,
        memory,
        cpu,
    })
}

/// Pressure that mostly hovers around the thresholds, where flapping would show.
fn edgy_step() -> impl Strategy<Value = Step> {
    let level = prop_oneof![
        60.0_f64..70.0,
        80.0_f64..90.0,
        93.0_f64..97.0,
        0.0_f64..=100.0
    ];
    (1_u64..=40, level, 0.0_f64..=100.0).prop_map(|(gap_secs, memory, cpu)| Step {
        gap_secs,
        memory,
        cpu,
    })
}

fn policy() -> impl Strategy<Value = ShedPolicy> {
    (
        1_u64..=120,
        1_u64..=60,
        1_u64..=300,
        1_u64..=300,
        1_u64..=60,
    )
        .prop_map(|(t3, t2, recovery, cooldown, stagger)| {
            let mut p = ShedPolicy::default();
            p.expendable.sustain = Duration::from_secs(t3);
            p.normal.sustain = Duration::from_secs(t2);
            p.recovery.sustain = Duration::from_secs(recovery);
            p.cooldown = Duration::from_secs(cooldown);
            p.stagger = Duration::from_secs(stagger);
            p
        })
}

fn candidates() -> Vec<ShedCandidate> {
    vec![
        candidate("db", Tier::Critical, Some(4_000)),
        candidate("cache", Tier::Critical, None),
        candidate("api", Tier::Normal, Some(2_000)),
        candidate("web", Tier::Normal, None),
        candidate("worker", Tier::Expendable, Some(3_000)),
        candidate("batch", Tier::Expendable, Some(10)),
    ]
}

/// Runs `steps`, applying every plan to the candidates; returns the transition
/// times, every stopped service and every stop plan's tiers.
struct Run {
    ctl: HysteresisController,
    candidates: Vec<ShedCandidate>,
    now: Timestamp,
    transitions: Vec<Timestamp>,
    stopped: BTreeSet<ServiceId>,
    restored: BTreeSet<ServiceId>,
    stopped_tiers: Vec<Tier>,
}

impl Run {
    fn new(policy: ShedPolicy) -> Self {
        let now = Timestamp::from_millis(1_000_000);
        Self {
            ctl: HysteresisController::new(policy, now),
            candidates: candidates(),
            now,
            transitions: Vec::new(),
            stopped: BTreeSet::new(),
            restored: BTreeSet::new(),
            stopped_tiers: Vec::new(),
        }
    }

    fn apply(&mut self, step: Step) -> ShedPlan {
        self.now = self.now.saturating_add(Duration::from_secs(step.gap_secs));
        let pressure = Pressure {
            memory_percent: step.memory,
            cpu_percent: step.cpu,
        };
        let plan = self.ctl.observe(pressure, &self.candidates, self.now);
        if plan.transitioned() {
            self.transitions.push(self.now);
        }
        for entry in &plan.stop {
            self.stopped_tiers.push(entry.tier);
            self.stopped.insert(entry.service.id);
            self.set_running(entry.service.id, false);
        }
        for entry in &plan.restore {
            self.restored.insert(entry.service.id);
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
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// At most one phase change per cooldown window, whatever the samples.
    #[test]
    fn never_flaps(policy in policy(), steps in prop::collection::vec(edgy_step(), 1..400)) {
        let mut run = Run::new(policy);
        for s in steps {
            run.apply(s);
        }
        for pair in run.transitions.windows(2) {
            prop_assert!(pair[1].duration_since(pair[0]) >= policy.cooldown);
        }
    }

    /// Critical services are never part of a stop plan.
    #[test]
    fn tier_1_is_never_stopped(policy in policy(), steps in prop::collection::vec(step(), 1..400)) {
        let mut run = Run::new(policy);
        for s in steps {
            run.apply(s);
        }
        prop_assert!(run.stopped_tiers.iter().all(|t| *t != Tier::Critical));
        prop_assert!(run.candidates.iter().filter(|c| c.tier == Tier::Critical).all(|c| c.running));
    }

    /// Recovery (and every restore) only happens below the recovery levels, which
    /// are below every trigger.
    #[test]
    fn never_recovers_above_a_trigger(
        policy in policy(),
        steps in prop::collection::vec(edgy_step(), 1..400),
    ) {
        let mut run = Run::new(policy);
        for s in steps {
            let plan = run.apply(s);
            let entered_recovery = plan.transitioned() && plan.to == ShedPhase::Recovering;
            if entered_recovery || !plan.restore.is_empty() {
                let pressure = Pressure { memory_percent: s.memory, cpu_percent: s.cpu };
                prop_assert!(!policy.expendable.exceeded_by(pressure));
                prop_assert!(policy.recovery.satisfied_by(pressure));
            }
        }
    }

    /// Once pressure stays low, every shed service comes back and the controller
    /// returns to Normal.
    #[test]
    fn every_shed_service_is_eventually_restored(
        policy in policy(),
        steps in prop::collection::vec(step(), 1..300),
    ) {
        let mut run = Run::new(policy);
        for s in steps {
            run.apply(s);
        }
        // Calm for long enough: sustain + cooldown + one stagger per service.
        let calm = Step { gap_secs: 5, memory: 10.0, cpu: 5.0 };
        let needed = policy.recovery.sustain + policy.cooldown * 2
            + policy.stagger * u32::try_from(run.candidates.len() + 1).unwrap();
        let mut elapsed = Duration::ZERO;
        while elapsed <= needed + Duration::from_secs(10) {
            run.apply(calm);
            elapsed += Duration::from_secs(5);
        }
        prop_assert_eq!(run.ctl.snapshot().phase, ShedPhase::Normal);
        prop_assert!(run.ctl.snapshot().shed.is_empty());
        prop_assert!(run.stopped.is_subset(&run.restored));
        prop_assert!(run.candidates.iter().all(|c| c.running));
    }
}
