//! The fleet at startup: node liveness and the local node.

use std::sync::Arc;

use tracing::info;
use zefir_domain::{NodeName, NodeRecord};

use super::{AppError, ControlPlane};
use crate::agent::NodeAgent;
use crate::fleet::{AgentDirectory, DirectoryEntry};

/// The agent embedded in the Control Plane process (`--with-agent`) and the
/// name of the node it manages (`node_name`).
#[derive(Clone)]
pub struct LocalAgent {
    /// The node's name.
    pub name: NodeName,
    /// Its agent (an [`InProcessAgent`](crate::agent::InProcessAgent)).
    pub agent: Arc<dyn NodeAgent>,
}

impl std::fmt::Debug for LocalAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalAgent")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

impl ControlPlane {
    /// The nodes this Control Plane reaches.
    #[must_use]
    pub fn fleet(&self) -> &Arc<AgentDirectory> {
        &self.fleet
    }

    /// Prepares the fleet. Call once at startup, before serving requests or
    /// agent sessions and before [`Self::recover`]:
    ///
    /// 1. nodes left `online` by a previous process (a crash skips the
    ///    offline transition) are marked offline: no session is open yet;
    /// 2. with `local`, the local node's `nodes` row (`local = 1`, no
    ///    certificate) is created or renamed and marked online, deployments
    ///    recorded before the fleet existed are assigned to it, and its agent
    ///    joins [`Self::fleet`] as the default node.
    ///
    /// Returns the local node's record.
    ///
    /// # Errors
    ///
    /// `Conflict` if a remote node already has the local node's name;
    /// persistence failures.
    pub async fn start_fleet(
        &self,
        local: Option<LocalAgent>,
    ) -> Result<Option<NodeRecord>, AppError> {
        let reset = self.repos.nodes.reset_online().await?;
        if reset > 0 {
            info!(
                count = reset,
                "nodes left online by a previous run marked offline"
            );
        }
        let Some(local) = local else {
            return Ok(None);
        };
        let record = self
            .repos
            .nodes
            .register_local(&local.name, env!("CARGO_PKG_VERSION"), self.clock.now())
            .await
            .map_err(|err| match AppError::from(err) {
                AppError::Conflict(_) => AppError::Conflict(format!(
                    "node name `{}` is taken by an enrolled node: choose another node_name",
                    local.name
                )),
                other => other,
            })?;
        self.fleet.insert(DirectoryEntry {
            id: record.node.id,
            name: record.node.name.clone(),
            local: true,
            agent: local.agent,
        });
        info!(node = %record.node.name, id = %record.node.id, "local node registered");
        Ok(Some(record))
    }
}
