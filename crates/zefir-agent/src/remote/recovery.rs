//! Recovery of a remote node's own interrupted deployments.

use tracing::{info, warn};
use zefir_domain::ports::DeploymentRepository;

use super::LocalWorkloads;
use crate::AgentError;
use crate::node::NodeOps;

/// Cleans up every deployment of this node that an agent restart interrupted,
/// with [`NodeOps::recover`]. Call once at startup, before the node accepts
/// commands; returns how many deployments were recovered.
///
/// `deployments` should be the node's [`super::OutboxDeploymentRepository`], so
/// the final state of each recovered deployment reaches the Control Plane. A
/// deployment whose service is no longer in the desired state, or whose
/// recovery fails, is logged and left as it is.
///
/// # Errors
///
/// The repository's error while listing active deployments.
pub async fn recover_interrupted(
    deployments: &dyn DeploymentRepository,
    workloads: &LocalWorkloads,
    ops: &NodeOps,
) -> Result<usize, AgentError> {
    let mut recovered = 0;
    for deployment in deployments.list_active().await? {
        let id = deployment.id;
        let definition = match workloads.definition(deployment.service_id).await {
            Ok(Some(definition)) => definition,
            Ok(None) => {
                warn!(deployment = %id, service = %deployment.service_id, "cannot recover deployment: its service is not in the desired state");
                continue;
            }
            Err(err) => {
                warn!(deployment = %id, error = %err, "cannot recover deployment");
                continue;
            }
        };
        match ops.recover(deployment, definition).await {
            Ok(done) => {
                recovered += 1;
                info!(deployment = %id, status = %done.status, "recovered interrupted deployment");
            }
            Err(err) => warn!(deployment = %id, error = %err, "could not recover deployment"),
        }
    }
    Ok(recovered)
}
