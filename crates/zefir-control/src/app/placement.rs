//! Placement: the nodes each service runs on, the desired state every remote
//! node caches, and node tags.
//!
//! A service's nodes come from [`zefir_domain::resolve`] over the fleet's
//! `nodes` rows (`ControlPlane::node_views`); the
//! [`AgentDirectory`](crate::fleet::AgentDirectory) says how each one is
//! reached. A remote node
//! caches the services placed on it as a complete `DesiredSnapshot`: after each
//! `Welcome` ([`ControlPlane::desired_source`]) and whenever an intent change
//! affects it (`ControlPlane::push_desired`).

use std::collections::BTreeSet;
use std::sync::{Arc, Weak};

use async_trait::async_trait;
use tracing::{info, warn};
use zefir_domain::{
    DesiredSnapshot, NodeId, NodeName, NodeRecord, NodeTag, NodeView, PlacementError,
    PlacementTargets, Project, Service, resolve,
};

use super::{AppError, ControlPlane, definition};
use crate::fleet::{DesiredSource, DirectoryEntry, open_definition};

impl From<PlacementError> for AppError {
    fn from(err: PlacementError) -> Self {
        match err {
            PlacementError::NoNodes => Self::Unavailable(
                "no node is attached to this Control Plane (start it with --with-agent or enroll \
                 a node)"
                    .to_owned(),
            ),
            other => Self::Conflict(other.to_string()),
        }
    }
}

/// The nodes `service` runs on, by id (see [`resolve`]).
pub(super) fn placed(service: &Service, views: &[NodeView]) -> Result<Vec<NodeId>, PlacementError> {
    resolve(service.placement.as_ref(), &PlacementTargets::all(), views)
}

/// [`placed`], empty when the placement selects no node (best-effort work).
pub(super) fn placed_or_none(service: &Service, views: &[NodeView]) -> BTreeSet<NodeId> {
    placed(service, views)
        .map(|ids| ids.into_iter().collect())
        .unwrap_or_default()
}

impl ControlPlane {
    /// The fleet as placement sees it: every `nodes` row, except the local
    /// node's while this process runs no embedded agent (decision 1: the local
    /// node is the default only "with `--with-agent`").
    pub(super) async fn node_views(&self) -> Result<Vec<NodeView>, AppError> {
        let local = self.fleet.local().map(|entry| entry.id);
        Ok(self
            .repos
            .nodes
            .list()
            .await?
            .iter()
            .filter(|record| !record.local || local == Some(record.node.id))
            .map(NodeView::from)
            .collect())
    }

    /// The directory entry of a placed node.
    ///
    /// # Errors
    ///
    /// `Unavailable` if this process does not reach it (a remote node while no
    /// `[grpc]` listener serves remote agents).
    pub(super) fn entry(&self, id: NodeId, views: &[NodeView]) -> Result<DirectoryEntry, AppError> {
        self.fleet.get(id).ok_or_else(|| {
            let name = views
                .iter()
                .find(|view| view.id == id)
                .map_or_else(|| id.to_string(), |view| view.name.to_string());
            AppError::Unavailable(format!(
                "node `{name}` is not reachable: this control plane serves no remote agents \
                 ([grpc])"
            ))
        })
    }

    /// Every node `service` runs on.
    ///
    /// # Errors
    ///
    /// `Conflict` when the placement selects no node (`409` "set a
    /// placement" for an unplaced service on a fleet without a default node),
    /// `Unavailable` without nodes or when one of them is not reachable.
    pub(super) async fn service_nodes(
        &self,
        service: &Service,
    ) -> Result<Vec<DirectoryEntry>, AppError> {
        let views = self.node_views().await?;
        placed(service, &views)?
            .into_iter()
            .map(|id| self.entry(id, &views))
            .collect()
    }

    /// The first reachable node `service` runs on, for reads that one node
    /// answers (logs, metrics, health) until per-node routes exist.
    ///
    /// # Errors
    ///
    /// Like [`Self::service_nodes`], when no node is reachable.
    pub(super) async fn primary_node(&self, service: &Service) -> Result<DirectoryEntry, AppError> {
        let views = self.node_views().await?;
        let ids = placed(service, &views)?;
        if let Some(entry) = ids.iter().find_map(|id| self.fleet.get(*id)) {
            return Ok(entry);
        }
        // `resolve` never selects nothing; the first node names the error.
        match ids.first() {
            Some(id) => self.entry(*id, &views),
            None => Err(PlacementError::NoNodes.into()),
        }
    }

    /// The reachable nodes among `ids` (best-effort work skips the others).
    pub(super) fn reachable(&self, ids: &BTreeSet<NodeId>) -> Vec<DirectoryEntry> {
        ids.iter().filter_map(|id| self.fleet.get(*id)).collect()
    }

    /// Every service of every project.
    pub(super) async fn catalog(&self) -> Result<Vec<(Project, Service)>, AppError> {
        let mut catalog = Vec::new();
        for project in self.repos.projects.list().await? {
            for service in self.repos.services.list_by_project(project.id).await? {
                catalog.push((project.clone(), service));
            }
        }
        Ok(catalog)
    }

    /// The complete desired state of `node`: every service placed on it, with
    /// its secrets opened. `None` for the local node (its agent reads `cp.db`)
    /// and for unknown nodes.
    async fn desired_snapshot(&self, node: NodeId) -> Result<Option<DesiredSnapshot>, AppError> {
        let views = self.node_views().await?;
        if views.iter().all(|view| view.id != node || view.local) {
            return Ok(None);
        }
        let mut services = Vec::new();
        for (project, service) in self.catalog().await? {
            if !placed_or_none(&service, &views).contains(&node) {
                continue;
            }
            // The revision is the service's `updated_at`; a secret change does
            // not move it, the agent applies every snapshot anyway.
            let revision = service.updated_at.as_millis();
            let definition = definition(&self.repos, project, service).await?;
            services
                .push(open_definition(self.cipher.as_ref(), definition)?.into_desired(revision));
        }
        Ok(Some(DesiredSnapshot {
            services,
            complete: true,
        }))
    }

    /// Sends a fresh complete desired state to every node of `nodes` that holds
    /// a session (best effort: a node that is offline gets one after its next
    /// `Welcome`). Pushes are serialized, so a node receives them in the order
    /// they were built.
    pub(super) async fn push_desired(&self, nodes: impl IntoIterator<Item = NodeId>) {
        let Some(server) = self.remote.get() else {
            return;
        };
        let nodes: BTreeSet<NodeId> = nodes
            .into_iter()
            .filter(|node| server.is_connected(*node))
            .collect();
        if nodes.is_empty() {
            return;
        }
        let _ordered = self.desired_push.lock().await;
        for node in nodes {
            match self.desired_snapshot(node).await {
                Ok(Some(snapshot)) => {
                    let count = snapshot.services.len();
                    if server.push_desired(node, snapshot) {
                        info!(%node, services = count, "desired state pushed");
                    }
                }
                Ok(None) => {}
                Err(err) => warn!(%node, error = %err, "cannot build the desired state"),
            }
        }
    }

    /// The [`DesiredSource`] of the fleet server: each remote node's complete
    /// desired state after its `Welcome`. Holds the Control Plane weakly.
    #[must_use]
    pub fn desired_source(self: &Arc<Self>) -> Arc<dyn DesiredSource> {
        Arc::new(NodeDesiredState(Arc::downgrade(self)))
    }

    /// Replaces the tags of the node named `name`. Services placed on it by
    /// tag follow at once: the node's desired state is pushed, and the
    /// services it no longer satisfies are removed from it (best effort; a
    /// service it now satisfies runs there after its next deployment).
    ///
    /// # Errors
    ///
    /// `Invalid` name or tag, `NotFound` node, `Conflict` for a revoked
    /// node, persistence failures.
    pub async fn set_node_tags(&self, name: &str, tags: &[String]) -> Result<NodeRecord, AppError> {
        let name = NodeName::new(name)?;
        let tags = tags
            .iter()
            .map(|tag| NodeTag::new(tag.as_str()))
            .collect::<Result<BTreeSet<_>, _>>()?;
        let id = self
            .repos
            .nodes
            .list()
            .await?
            .into_iter()
            .find(|record| record.node.name == name)
            .ok_or_else(|| AppError::NotFound(format!("node `{name}`")))?
            .node
            .id;
        let before = self.node_views().await?;
        let catalog = self.catalog().await?;
        let record = self.repos.nodes.set_tags(id, &tags).await?;
        let after = self.node_views().await?;
        info!(node = %name, tags = ?tags.iter().map(NodeTag::as_str).collect::<Vec<_>>(), "node tags set");

        let node = self.fleet.get(id);
        for (project, service) in catalog {
            let lost = placed_or_none(&service, &before).contains(&id)
                && !placed_or_none(&service, &after).contains(&id);
            if let (true, Some(node)) = (lost, &node) {
                self.remove_from(node, &project, service).await;
            }
        }
        self.push_desired([id]).await;
        Ok(record)
    }

    /// Best effort: removes `service` from `node`, which no longer runs it.
    pub(super) async fn remove_from(
        &self,
        node: &DirectoryEntry,
        project: &Project,
        service: Service,
    ) {
        let name = service.name.clone();
        let result = match self.definition(project.clone(), service).await {
            Ok(def) => node.agent.remove(def).await.map_err(AppError::from),
            Err(err) => Err(err),
        };
        match result {
            Ok(()) => {
                info!(service = %name, node = %node.name, "service removed from a node it left");
            }
            Err(err) => {
                warn!(service = %name, node = %node.name, error = %err, "could not remove the service from a node it left");
            }
        }
    }
}

/// [`DesiredSource`] over a weakly held [`ControlPlane`].
struct NodeDesiredState(Weak<ControlPlane>);

#[async_trait]
impl DesiredSource for NodeDesiredState {
    async fn snapshot(&self, node: NodeId) -> Result<Option<DesiredSnapshot>, String> {
        let Some(app) = self.0.upgrade() else {
            return Ok(None);
        };
        app.desired_snapshot(node).await.map_err(|err| match err {
            AppError::Internal(details) => details,
            other => other.to_string(),
        })
    }
}
