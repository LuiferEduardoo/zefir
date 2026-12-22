//! The fleet: node liveness and the local node at startup, remote nodes
//! registered by the operator (manual PKI) or enrolled ([`super::enroll`]),
//! attached to the directory, and their revocation.

use std::collections::BTreeSet;
use std::sync::Arc;

use tracing::info;
use zefir_domain::{
    Node, NodeCertificate, NodeId, NodeName, NodeRecord, NodeStatus, NodeTag, ValidationError,
};

use super::{AppError, ControlPlane};
use crate::agent::NodeAgent;
use crate::fleet::{AgentDirectory, DirectoryEntry, FleetServer};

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

    /// Registers a remote node whose agent authenticates with `certificate`
    /// (manual PKI: the operator issued it from the fleet CA). The node is
    /// pending until its agent connects; it joins [`Self::fleet`] at once when
    /// this process serves remote agents, otherwise at the next
    /// [`Self::attach_remote_nodes`] (Control Plane startup).
    ///
    /// # Errors
    ///
    /// `Invalid` if the certificate already expired; `Conflict` if the name or
    /// the certificate is taken; persistence failures.
    pub async fn add_node(
        &self,
        name: NodeName,
        tags: BTreeSet<NodeTag>,
        certificate: NodeCertificate,
    ) -> Result<Node, AppError> {
        let now = self.clock.now();
        if !certificate.is_valid_at(now) {
            return Err(ValidationError::new(
                "certificate",
                &certificate.fingerprint,
                "the certificate has expired",
            )
            .into());
        }
        let node = Node {
            id: NodeId::generate(),
            name,
            tags,
            created_at: now,
        };
        self.repos
            .nodes
            .insert_with_certificate(&node, &certificate)
            .await
            .map_err(|err| match AppError::from(err) {
                AppError::Conflict(_) => AppError::Conflict(format!(
                    "node name `{}` or this certificate is already registered",
                    node.name
                )),
                other => other,
            })?;
        info!(node = %node.name, id = %node.id, fingerprint = %certificate.fingerprint, "remote node registered");
        self.attach_remote(&node);
        Ok(node)
    }

    /// Adds a remote node to [`Self::fleet`], reached through the fleet
    /// server, if this process serves remote agents (a command-line process
    /// does not: the server attaches the node at its next start).
    pub(super) fn attach_remote(&self, node: &Node) {
        if let Some(server) = self.remote.get() {
            self.fleet.insert(DirectoryEntry {
                id: node.id,
                name: node.name.clone(),
                local: false,
                agent: Arc::new(server.agent(node.id, node.name.clone())),
            });
        }
    }

    /// Revokes the remote node named `name`: it is marked revoked (its
    /// certificates are refused from now on), leaves [`Self::fleet`] and its
    /// open session, if any, is closed. Revoking a revoked node changes
    /// nothing. A revocation recorded by another process (the command line)
    /// closes the session at the node's next heartbeat.
    ///
    /// Returns the node's record, revoked.
    ///
    /// # Errors
    ///
    /// `Invalid` for a malformed name, `NotFound` for an unknown node,
    /// `Conflict` for the local node, persistence failures.
    pub async fn revoke_node(&self, name: &str) -> Result<NodeRecord, AppError> {
        let name = NodeName::new(name)?;
        let mut record = self
            .repos
            .nodes
            .list()
            .await?
            .into_iter()
            .find(|record| record.node.name == name)
            .ok_or_else(|| AppError::NotFound(format!("node `{name}`")))?;
        if record.local {
            return Err(AppError::Conflict(
                "the local node cannot be revoked".to_owned(),
            ));
        }
        let id = record.node.id;
        let changed = self.repos.nodes.revoke(id).await?;
        self.fleet.remove(id);
        let disconnected = self
            .remote
            .get()
            .is_some_and(|server| server.disconnect(id));
        if changed {
            info!(node = %name, %id, disconnected, "node revoked");
        }
        record.status = NodeStatus::Revoked;
        Ok(record)
    }

    /// Adds every remote node that is not revoked to [`Self::fleet`], reached
    /// through `server` (its agent answers `Unavailable` while the node has no
    /// session), and keeps `server` to attach nodes enrolled or registered
    /// later and to disconnect revoked ones. Call once at startup, after
    /// [`Self::start_fleet`]. Returns how many were attached.
    ///
    /// # Errors
    ///
    /// Persistence failures.
    pub async fn attach_remote_nodes(&self, server: &Arc<FleetServer>) -> Result<usize, AppError> {
        // Only the first server is kept: there is one listener per process.
        let _ = self.remote.set(Arc::clone(server));
        let mut attached = 0;
        for record in self.repos.nodes.list().await? {
            if record.local || record.status.is_revoked() {
                continue;
            }
            let NodeRecord { node, .. } = record;
            self.fleet.insert(DirectoryEntry {
                id: node.id,
                name: node.name.clone(),
                local: false,
                agent: Arc::new(server.agent(node.id, node.name)),
            });
            attached += 1;
        }
        if attached > 0 {
            info!(count = attached, "remote nodes attached");
        }
        Ok(attached)
    }
}
