//! Priority Shedding: policy, controller state and status.

use std::time::Duration;

use zefir_domain::Timestamp;
use zefir_domain::shedding::{
    RecoveryRule, ShedAction, ShedActionKind, ShedEntry, ShedPhase, ShedPolicy, ShedSnapshot,
    ShedTrigger,
};
use zefir_proto::v1 as pb;

use super::service::{decode_tier, encode_tier};
use super::{FromProto, IntoProto, WireError, at, decode_all, encode_all, enum_mapping, millis};
use super::{parse, required};
use crate::shedding::{PolicySource, ShedStatus};

enum_mapping! {
    /// [`PolicySource`].
    decode_source, encode_source, pb::PolicySource => PolicySource {
        Config <=> PolicySource::Config,
        Api <=> PolicySource::Api,
    }
}

enum_mapping! {
    /// [`ShedPhase`].
    decode_phase, encode_phase, pb::ShedPhase => ShedPhase {
        Normal <=> ShedPhase::Normal,
        SheddingT3 <=> ShedPhase::SheddingT3,
        SheddingT2 <=> ShedPhase::SheddingT2,
        Recovering <=> ShedPhase::Recovering,
    }
}

enum_mapping! {
    /// [`ShedActionKind`].
    decode_action_kind, encode_action_kind, pb::ShedActionKind => ShedActionKind {
        Stop <=> ShedActionKind::Stop,
        Restore <=> ShedActionKind::Restore,
        Release <=> ShedActionKind::Release,
    }
}

impl FromProto<pb::ShedTrigger> for ShedTrigger {
    fn from_proto(proto: pb::ShedTrigger) -> Result<Self, WireError> {
        Ok(Self {
            memory_percent: proto.memory_percent,
            cpu_percent: proto.cpu_percent,
            sustain: Duration::from_millis(proto.sustain_ms),
        })
    }
}

impl IntoProto<pb::ShedTrigger> for ShedTrigger {
    fn into_proto(self) -> pb::ShedTrigger {
        pb::ShedTrigger {
            memory_percent: self.memory_percent,
            cpu_percent: self.cpu_percent,
            sustain_ms: millis(self.sustain),
        }
    }
}

impl FromProto<pb::RecoveryRule> for RecoveryRule {
    fn from_proto(proto: pb::RecoveryRule) -> Result<Self, WireError> {
        Ok(Self {
            memory_percent: proto.memory_percent,
            cpu_percent: proto.cpu_percent,
            sustain: Duration::from_millis(proto.sustain_ms),
        })
    }
}

impl IntoProto<pb::RecoveryRule> for RecoveryRule {
    fn into_proto(self) -> pb::RecoveryRule {
        pb::RecoveryRule {
            memory_percent: self.memory_percent,
            cpu_percent: self.cpu_percent,
            sustain_ms: millis(self.sustain),
        }
    }
}

impl FromProto<pb::ShedPolicy> for ShedPolicy {
    fn from_proto(proto: pb::ShedPolicy) -> Result<Self, WireError> {
        Ok(Self {
            enabled: proto.enabled,
            expendable: ShedTrigger::from_proto(required("policy.expendable", proto.expendable)?)?,
            normal: ShedTrigger::from_proto(required("policy.normal", proto.normal)?)?,
            recovery: RecoveryRule::from_proto(required("policy.recovery", proto.recovery)?)?,
            cooldown: Duration::from_millis(proto.cooldown_ms),
            stagger: Duration::from_millis(proto.stagger_ms),
        })
    }
}

impl IntoProto<pb::ShedPolicy> for ShedPolicy {
    fn into_proto(self) -> pb::ShedPolicy {
        pb::ShedPolicy {
            enabled: self.enabled,
            expendable: Some(self.expendable.into_proto()),
            normal: Some(self.normal.into_proto()),
            recovery: Some(self.recovery.into_proto()),
            cooldown_ms: millis(self.cooldown),
            stagger_ms: millis(self.stagger),
        }
    }
}

impl FromProto<pb::ShedAction> for ShedAction {
    fn from_proto(proto: pb::ShedAction) -> Result<Self, WireError> {
        Ok(Self {
            kind: decode_action_kind("shed_action.kind", proto.kind)?,
            services: decode_all(proto.services)?,
            at: at(proto.at),
        })
    }
}

impl IntoProto<pb::ShedAction> for ShedAction {
    fn into_proto(self) -> pb::ShedAction {
        pb::ShedAction {
            kind: encode_action_kind(self.kind),
            services: encode_all(self.services),
            at: self.at.as_millis(),
        }
    }
}

impl FromProto<pb::ShedEntry> for ShedEntry {
    fn from_proto(proto: pb::ShedEntry) -> Result<Self, WireError> {
        Ok(Self {
            service: FromProto::from_proto(required("shed_entry.service", proto.service)?)?,
            tier: decode_tier("shed_entry.tier", proto.tier)?,
            since: at(proto.since),
        })
    }
}

impl IntoProto<pb::ShedEntry> for ShedEntry {
    fn into_proto(self) -> pb::ShedEntry {
        pb::ShedEntry {
            service: Some(self.service.into_proto()),
            tier: encode_tier(self.tier),
            since: self.since.as_millis(),
        }
    }
}

impl FromProto<pb::ShedSnapshot> for ShedSnapshot {
    fn from_proto(proto: pb::ShedSnapshot) -> Result<Self, WireError> {
        Ok(Self {
            phase: decode_phase("shed_state.phase", proto.phase)?,
            since: at(proto.since),
            last_transition: proto.last_transition.map(at),
            last_action: proto.last_action.map(ShedAction::from_proto).transpose()?,
            shed: decode_all(proto.shed)?,
            restored: decode_all(proto.restored)?,
            pinned: proto
                .pinned
                .iter()
                .map(|id| parse("shed_state.pinned", id))
                .collect::<Result<_, _>>()?,
            paused: proto.paused,
        })
    }
}

impl IntoProto<pb::ShedSnapshot> for ShedSnapshot {
    fn into_proto(self) -> pb::ShedSnapshot {
        pb::ShedSnapshot {
            phase: encode_phase(self.phase),
            since: self.since.as_millis(),
            last_transition: self.last_transition.map(Timestamp::as_millis),
            last_action: self.last_action.map(IntoProto::into_proto),
            shed: encode_all(self.shed),
            restored: encode_all(self.restored),
            pinned: self.pinned.iter().map(ToString::to_string).collect(),
            paused: self.paused,
        }
    }
}

impl FromProto<pb::ShedStatus> for ShedStatus {
    fn from_proto(proto: pb::ShedStatus) -> Result<Self, WireError> {
        Ok(Self {
            policy: ShedPolicy::from_proto(required("shed_status.policy", proto.policy)?)?,
            source: decode_source("shed_status.source", proto.source)?,
            state: ShedSnapshot::from_proto(required("shed_status.state", proto.state)?)?,
        })
    }
}

impl IntoProto<pb::ShedStatus> for ShedStatus {
    fn into_proto(self) -> pb::ShedStatus {
        pb::ShedStatus {
            policy: Some(self.policy.into_proto()),
            source: encode_source(self.source),
            state: Some(self.state.into_proto()),
        }
    }
}
