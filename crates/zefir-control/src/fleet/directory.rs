//! [`AgentDirectory`]: the nodes the Control Plane can reach, by id.

use std::collections::BTreeMap;
use std::sync::{Arc, PoisonError, RwLock};

use thiserror::Error;
use zefir_domain::{NodeId, NodeName};

use crate::agent::NodeAgent;

/// One node of the [`AgentDirectory`]: its agent and what routing needs to
/// know about it.
#[derive(Clone)]
pub struct DirectoryEntry {
    /// The node (`nodes.id`).
    pub id: NodeId,
    /// Its name, for messages and alerts.
    pub name: NodeName,
    /// `true` for the node the Control Plane runs on: its agent is embedded
    /// (an `InProcessAgent`) and reports deploy outcomes through the return
    /// value of [`NodeAgent::deploy`]. A remote node's outcomes arrive as
    /// snapshots through the [`ProgressSink`](super::ProgressSink).
    pub local: bool,
    /// How the Control Plane reaches it.
    pub agent: Arc<dyn NodeAgent>,
}

impl std::fmt::Debug for DirectoryEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectoryEntry")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("local", &self.local)
            .finish_non_exhaustive()
    }
}

/// Why [`AgentDirectory::default_node`] has no answer.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum NoDefaultNode {
    /// No node is attached.
    #[error("no node is attached")]
    Empty,
    /// Several remote nodes and no local one: the caller must choose.
    #[error("{0} nodes are attached and none runs the Control Plane")]
    Ambiguous(usize),
}

/// The fleet as the Control Plane's use cases see it: every reachable node
/// ([`NodeId`] → [`NodeAgent`] plus its metadata).
///
/// The local node (all-in-one mode, at most one) is registered at startup;
/// remote nodes are registered as they are enrolled. Liveness is not kept
/// here: a remote node stays in the directory while offline and its agent
/// answers `Unavailable`.
#[derive(Debug, Default)]
pub struct AgentDirectory {
    nodes: RwLock<BTreeMap<NodeId, DirectoryEntry>>,
}

impl AgentDirectory {
    /// An empty directory: every operation that needs a node answers `503`.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn read(&self) -> std::sync::RwLockReadGuard<'_, BTreeMap<NodeId, DirectoryEntry>> {
        // Entries are replaced whole, so a poisoned lock holds a consistent map.
        self.nodes.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, BTreeMap<NodeId, DirectoryEntry>> {
        self.nodes.write().unwrap_or_else(PoisonError::into_inner)
    }

    /// Adds `entry`, replacing the entry of the same node. A local entry also
    /// replaces any other local one (there is at most one). Returns the entries
    /// it replaced.
    pub fn insert(&self, entry: DirectoryEntry) -> Vec<DirectoryEntry> {
        let mut nodes = self.write();
        let mut replaced = Vec::new();
        if entry.local {
            let others: Vec<NodeId> = nodes
                .values()
                .filter(|e| e.local && e.id != entry.id)
                .map(|e| e.id)
                .collect();
            replaced.extend(others.iter().filter_map(|id| nodes.remove(id)));
        }
        replaced.extend(nodes.insert(entry.id, entry));
        replaced
    }

    /// Removes a node (revocation); returns its entry if it was attached.
    pub fn remove(&self, id: NodeId) -> Option<DirectoryEntry> {
        self.write().remove(&id)
    }

    /// The entry of a node.
    #[must_use]
    pub fn get(&self, id: NodeId) -> Option<DirectoryEntry> {
        self.read().get(&id).cloned()
    }

    /// The local node, if the Control Plane runs with an embedded agent.
    #[must_use]
    pub fn local(&self) -> Option<DirectoryEntry> {
        self.read().values().find(|e| e.local).cloned()
    }

    /// Every attached node, by name.
    #[must_use]
    pub fn list(&self) -> Vec<DirectoryEntry> {
        let mut entries: Vec<_> = self.read().values().cloned().collect();
        entries.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
        entries
    }

    /// How many nodes are attached.
    #[must_use]
    pub fn len(&self) -> usize {
        self.read().len()
    }

    /// Returns `true` if no node is attached.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.read().is_empty()
    }

    /// The node an operation without a node targets (decision 1 of plan 0002
    /// for services without a placement): the local node, otherwise the only
    /// attached node.
    ///
    /// # Errors
    ///
    /// [`NoDefaultNode`] without nodes, or with several and none local.
    pub fn default_node(&self) -> Result<DirectoryEntry, NoDefaultNode> {
        let nodes = self.read();
        if let Some(local) = nodes.values().find(|e| e.local) {
            return Ok(local.clone());
        }
        let mut all = nodes.values();
        match (all.next(), all.next()) {
            (None, _) => Err(NoDefaultNode::Empty),
            (Some(only), None) => Ok(only.clone()),
            (Some(_), Some(_)) => Err(NoDefaultNode::Ambiguous(nodes.len())),
        }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::agent::NodeAgent;

    /// An agent that supports nothing: the directory never calls it.
    struct Idle;

    #[async_trait::async_trait]
    impl NodeAgent for Idle {
        async fn deploy(
            &self,
            _request: zefir_agent::DeployRequest,
        ) -> Result<zefir_domain::Deployment, zefir_agent::AgentError> {
            Err(zefir_agent::AgentError::Unavailable("idle".to_owned()))
        }

        async fn recover(
            &self,
            _deployment: zefir_domain::Deployment,
            _definition: zefir_agent::ServiceDefinition,
        ) -> Result<zefir_domain::Deployment, zefir_agent::AgentError> {
            Err(zefir_agent::AgentError::Unavailable("idle".to_owned()))
        }

        async fn start(
            &self,
            _definition: zefir_agent::ServiceDefinition,
        ) -> Result<(), zefir_agent::AgentError> {
            Ok(())
        }

        async fn stop(
            &self,
            _definition: zefir_agent::ServiceDefinition,
        ) -> Result<(), zefir_agent::AgentError> {
            Ok(())
        }

        async fn restart(
            &self,
            _definition: zefir_agent::ServiceDefinition,
        ) -> Result<(), zefir_agent::AgentError> {
            Ok(())
        }

        async fn remove(
            &self,
            _definition: zefir_agent::ServiceDefinition,
        ) -> Result<(), zefir_agent::AgentError> {
            Ok(())
        }

        async fn sync_route(
            &self,
            _definition: zefir_agent::ServiceDefinition,
        ) -> Result<(), zefir_agent::AgentError> {
            Ok(())
        }
    }

    fn entry(name: &str, local: bool) -> DirectoryEntry {
        DirectoryEntry {
            id: NodeId::generate(),
            name: NodeName::new(name).unwrap(),
            local,
            agent: Arc::new(Idle),
        }
    }

    #[test]
    fn an_empty_directory_has_no_default_node() {
        let fleet = AgentDirectory::new();
        assert!(fleet.is_empty());
        assert_eq!(fleet.default_node().unwrap_err(), NoDefaultNode::Empty);
        assert!(fleet.local().is_none());
    }

    #[test]
    fn the_local_node_is_the_default() {
        let fleet = AgentDirectory::new();
        fleet.insert(entry("edge-1", false));
        let local = entry("main", true);
        fleet.insert(local.clone());
        fleet.insert(entry("edge-2", false));
        assert_eq!(fleet.default_node().unwrap().id, local.id);
        assert_eq!(fleet.local().unwrap().id, local.id);
    }

    #[test]
    fn a_single_remote_node_is_the_default() {
        let fleet = AgentDirectory::new();
        let only = entry("edge-1", false);
        fleet.insert(only.clone());
        assert_eq!(fleet.default_node().unwrap().id, only.id);
        fleet.insert(entry("edge-2", false));
        assert_eq!(
            fleet.default_node().unwrap_err(),
            NoDefaultNode::Ambiguous(2)
        );
    }

    #[test]
    fn entries_are_replaced_and_removed() {
        let fleet = AgentDirectory::new();
        let first = entry("main", true);
        assert!(fleet.insert(first.clone()).is_empty());
        let renamed = DirectoryEntry {
            name: NodeName::new("renamed").unwrap(),
            ..first.clone()
        };
        let replaced = fleet.insert(renamed);
        assert_eq!(replaced.len(), 1);
        assert_eq!(fleet.get(first.id).unwrap().name.as_str(), "renamed");

        // A second local node replaces the first.
        let second = entry("other", true);
        let replaced = fleet.insert(second.clone());
        assert_eq!(
            replaced.iter().map(|e| e.id).collect::<Vec<_>>(),
            [first.id]
        );
        assert_eq!(fleet.len(), 1);
        assert_eq!(fleet.local().unwrap().id, second.id);

        let remote = entry("edge-1", false);
        fleet.insert(remote.clone());
        let names: Vec<_> = fleet.list().into_iter().map(|e| e.name).collect();
        assert_eq!(names[0].as_str(), "edge-1");
        assert_eq!(fleet.remove(remote.id).unwrap().id, remote.id);
        assert!(fleet.remove(remote.id).is_none());
        assert_eq!(fleet.len(), 1);
    }
}
