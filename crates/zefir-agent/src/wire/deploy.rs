//! Deployments, releases and deployment snapshots.

use zefir_domain::{
    DeployTrigger, Deployment, DeploymentEvent, DeploymentSnapshot, DeploymentStatus, Release,
    Timestamp,
};
use zefir_proto::v1 as pb;

use super::{FromProto, IntoProto, WireError, at, decode_all, encode_all, enum_mapping};
use super::{parse, required};

enum_mapping! {
    /// [`DeploymentStatus`].
    decode_status, encode_status, pb::DeploymentStatus => DeploymentStatus {
        Queued <=> DeploymentStatus::Queued,
        Pulling <=> DeploymentStatus::Pulling,
        Migrating <=> DeploymentStatus::Migrating,
        StartingCandidate <=> DeploymentStatus::StartingCandidate,
        Probing <=> DeploymentStatus::Probing,
        CuttingOver <=> DeploymentStatus::CuttingOver,
        Draining <=> DeploymentStatus::Draining,
        Succeeded <=> DeploymentStatus::Succeeded,
        RollingBack <=> DeploymentStatus::RollingBack,
        Failed <=> DeploymentStatus::Failed,
    }
}

enum_mapping! {
    /// [`DeployTrigger`].
    decode_trigger, encode_trigger, pb::DeployTrigger => DeployTrigger {
        Manual <=> DeployTrigger::Manual,
        Webhook <=> DeployTrigger::Webhook,
        Rollback <=> DeployTrigger::Rollback,
    }
}

/// `Deployment.node_id` does not cross the wire: a node is identified by its
/// session, never by what it sends, so decoded deployments carry `None` and the
/// Control Plane sets the node from the session (`zefir_control::fleet::ProgressSink`).
/// `Deployment.rollout_id` does not cross it either: only the Control Plane
/// groups deployments into rollouts.
impl FromProto<pb::Deployment> for Deployment {
    fn from_proto(proto: pb::Deployment) -> Result<Self, WireError> {
        Ok(Self {
            id: parse("deployment.id", &proto.id)?,
            service_id: parse("deployment.service_id", &proto.service_id)?,
            release_id: parse("deployment.release_id", &proto.release_id)?,
            node_id: None,
            rollout_id: None,
            status: decode_status("deployment.status", proto.status)?,
            trigger: decode_trigger("deployment.trigger", proto.trigger)?,
            started_at: at(proto.started_at),
            finished_at: proto.finished_at.map(at),
            error: proto.error,
        })
    }
}

impl IntoProto<pb::Deployment> for Deployment {
    fn into_proto(self) -> pb::Deployment {
        pb::Deployment {
            id: self.id.to_string(),
            service_id: self.service_id.to_string(),
            release_id: self.release_id.to_string(),
            status: encode_status(self.status),
            trigger: encode_trigger(self.trigger),
            started_at: self.started_at.as_millis(),
            finished_at: self.finished_at.map(Timestamp::as_millis),
            error: self.error,
        }
    }
}

impl FromProto<pb::Release> for Release {
    fn from_proto(proto: pb::Release) -> Result<Self, WireError> {
        Ok(Self {
            id: parse("release.id", &proto.id)?,
            service_id: parse("release.service_id", &proto.service_id)?,
            image: parse("release.image", &proto.image)?,
            digest: proto
                .digest
                .map(|digest| parse("release.digest", &digest))
                .transpose()?,
            created_at: at(proto.created_at),
            deployed_at: proto.deployed_at.map(at),
        })
    }
}

impl IntoProto<pb::Release> for Release {
    fn into_proto(self) -> pb::Release {
        pb::Release {
            id: self.id.to_string(),
            service_id: self.service_id.to_string(),
            image: self.image.to_string(),
            digest: self.digest.map(|digest| digest.to_string()),
            created_at: self.created_at.as_millis(),
            deployed_at: self.deployed_at.map(Timestamp::as_millis),
        }
    }
}

impl FromProto<pb::DeploymentEvent> for DeploymentEvent {
    fn from_proto(proto: pb::DeploymentEvent) -> Result<Self, WireError> {
        Ok(Self {
            deployment_id: parse("event.deployment_id", &proto.deployment_id)?,
            status: decode_status("event.status", proto.status)?,
            message: proto.message,
            output: proto.output,
            at: at(proto.at),
        })
    }
}

impl IntoProto<pb::DeploymentEvent> for DeploymentEvent {
    fn into_proto(self) -> pb::DeploymentEvent {
        pb::DeploymentEvent {
            deployment_id: self.deployment_id.to_string(),
            status: encode_status(self.status),
            message: self.message,
            at: self.at.as_millis(),
            output: self.output,
        }
    }
}

impl FromProto<pb::DeploymentSnapshot> for DeploymentSnapshot {
    fn from_proto(proto: pb::DeploymentSnapshot) -> Result<Self, WireError> {
        Ok(Self {
            deployment: Deployment::from_proto(required("snapshot.deployment", proto.deployment)?)?,
            events: decode_all(proto.events)?,
            release: Release::from_proto(required("snapshot.release", proto.release)?)?,
        })
    }
}

impl IntoProto<pb::DeploymentSnapshot> for DeploymentSnapshot {
    fn into_proto(self) -> pb::DeploymentSnapshot {
        pb::DeploymentSnapshot {
            deployment: Some(self.deployment.into_proto()),
            events: encode_all(self.events),
            release: Some(self.release.into_proto()),
        }
    }
}
