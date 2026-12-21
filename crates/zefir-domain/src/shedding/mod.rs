//! Priority Shedding (milestone M4), pure and driven by an injected clock.
//!
//! When a node runs out of memory (or CPU), stopping the least important services
//! keeps the important ones alive. Every service has a [`crate::Tier`]:
//!
//! | Tier | [`crate::Tier`] | Under pressure |
//! |---|---|---|
//! | 1 | `Critical` | never stopped |
//! | 2 | `Normal` | stopped under severe, sustained pressure, once tier 3 is shed |
//! | 3 | `Expendable` | stopped first |
//!
//! - [`ShedPolicy`]: thresholds, sustain durations, cooldown and stagger.
//! - [`HysteresisController`]: the state machine (`Normal → SheddingT3 →
//!   SheddingT2 → Recovering → Normal`) that turns [`Pressure`] samples into
//!   [`ShedPlan`]s.
//! - [`ShedSnapshot`]: its persistent state.

mod controller;
mod policy;

#[cfg(test)]
mod proptests;
#[cfg(test)]
mod tests;

pub use controller::{
    HysteresisController, ShedAction, ShedActionKind, ShedCandidate, ShedEntry, ShedPhase,
    ShedPlan, ShedSnapshot,
};
pub use policy::{Pressure, RecoveryRule, ShedPolicy, ShedTrigger};
