//! The container currently serving a service on a node.

use crate::{ImageRef, ReleaseId, ServiceId, Timestamp};

/// The live container of a service on this node: the agent's runtime truth.
///
/// Blue-green deploys give every container a distinct name, so the agent records
/// which one is live. It is updated at cutover, before the previous container is
/// drained, and is what crash recovery and start/stop/restart act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInstance {
    /// The service.
    pub service_id: ServiceId,
    /// The live container's name.
    pub container: String,
    /// The release it runs.
    pub release_id: ReleaseId,
    /// The image it was created from.
    pub image: ImageRef,
    /// When it became live.
    pub updated_at: Timestamp,
}
