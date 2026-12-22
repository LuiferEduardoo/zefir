//! Per-node reads and routing: the fleet as the API lists it, the node a
//! node-level operation (metrics, health, shedding) is sent to, and the nodes
//! of a service an operation targets (`?node=`), with each node's view of a
//! service ([`ServiceInstance`]).

use std::collections::BTreeSet;

use futures_util::future::join_all;
use zefir_agent::monitor::ServiceHealth;
use zefir_domain::monitor::{HealthState, ServiceRef};
use zefir_domain::{NodeId, NodeName, NodeRecord, NodeView, Service};

use super::placement::{placed, placed_or_none};
use super::{AppError, ControlPlane};
use crate::fleet::DirectoryEntry;
use zefir_domain::monitor::NodeLiveness;

/// A node as the API lists it: its `nodes` row plus what this process knows
/// about it right now.
#[derive(Debug, Clone)]
pub struct NodeInfo {
    /// The persisted record (status, version, tags, certificate...).
    pub record: NodeRecord,
    /// Whether this process reaches the node now: the embedded agent of the
    /// local node, or a remote node holding a session.
    pub connected: bool,
    /// The latest heartbeat the monitoring hub saw from the node (`None`
    /// without monitoring or before its first heartbeat).
    pub heartbeat: Option<NodeLiveness>,
}

/// [`NodeInfo`] plus the services placed on the node.
#[derive(Debug, Clone)]
pub struct NodeDetail {
    /// The node.
    pub info: NodeInfo,
    /// The services its placement resolves to, by project and name.
    pub services: Vec<ServiceRef>,
}

/// What a node reports about one service placed on it
/// ([`ControlPlane::instances`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstanceState {
    /// The node's monitor watches the service: its container should be
    /// running (the health says how it is doing).
    Running,
    /// The node answered and does not watch it: stopped, not deployed there
    /// yet, being deployed, or internal without a probe.
    Unmonitored,
    /// The node's Priority Shedding stopped it.
    Shed,
    /// The node cannot be asked: no session, or not reachable by this process.
    Offline,
    /// The node answered neither query (monitoring and shedding off, or an
    /// error).
    Unknown,
}

impl InstanceState {
    /// Stable string form, used by the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Unmonitored => "unmonitored",
            Self::Shed => "shed",
            Self::Offline => "offline",
            Self::Unknown => "unknown",
        }
    }
}

/// One node's view of a service.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceInstance {
    /// The node.
    pub node: NodeName,
    /// What the node reports.
    pub state: InstanceState,
    /// The health its monitor tracks, when it watches the service.
    pub health: Option<HealthState>,
}

impl ControlPlane {
    /// Every node of the fleet (revoked ones included), by name.
    ///
    /// # Errors
    ///
    /// Persistence failures.
    pub async fn nodes(&self) -> Result<Vec<NodeInfo>, AppError> {
        let mut records = self.repos.nodes.list().await?;
        records.sort_by(|a, b| a.node.name.as_str().cmp(b.node.name.as_str()));
        let heartbeats = self
            .monitoring
            .as_ref()
            .map(|hub| hub.nodes())
            .unwrap_or_default();
        Ok(records
            .into_iter()
            .map(|record| {
                let heartbeat = heartbeats
                    .iter()
                    .find(|(name, _)| *name == record.node.name)
                    .map(|(_, liveness)| *liveness);
                NodeInfo {
                    connected: self
                        .fleet
                        .get(record.node.id)
                        .is_some_and(|entry| entry.agent.is_connected()),
                    heartbeat,
                    record,
                }
            })
            .collect())
    }

    /// The node named `name` and the services placed on it.
    ///
    /// # Errors
    ///
    /// `Invalid` name, `NotFound` node, persistence failures.
    pub async fn node(&self, name: &str) -> Result<NodeDetail, AppError> {
        let name = NodeName::new(name)?;
        let info = self
            .nodes()
            .await?
            .into_iter()
            .find(|info| info.record.node.name == name)
            .ok_or_else(|| AppError::NotFound(format!("node `{name}`")))?;
        let views = self.node_views().await?;
        let id = info.record.node.id;
        let services = self
            .catalog()
            .await?
            .into_iter()
            .filter(|(_, service)| placed_or_none(service, &views).contains(&id))
            .map(|(project, service)| ServiceRef {
                id: service.id,
                project: project.name,
                name: service.name,
            })
            .collect();
        Ok(NodeDetail { info, services })
    }

    /// The node named `name`, as the directory reaches it.
    ///
    /// # Errors
    ///
    /// `Invalid` name, `NotFound` node, `Conflict` for a revoked node,
    /// `Unavailable` when this process does not reach it (the local node
    /// without an embedded agent, a remote node without `[grpc]`).
    pub(super) async fn named_node(&self, name: &str) -> Result<DirectoryEntry, AppError> {
        let name = NodeName::new(name)?;
        let record = self
            .repos
            .nodes
            .list()
            .await?
            .into_iter()
            .find(|record| record.node.name == name)
            .ok_or_else(|| AppError::NotFound(format!("node `{name}`")))?;
        if record.status.is_revoked() {
            return Err(AppError::Conflict(format!("node `{name}` is revoked")));
        }
        self.fleet.get(record.node.id).ok_or_else(|| {
            AppError::Unavailable(if record.local {
                format!(
                    "node `{name}` runs no embedded agent: start the control plane with \
                     --with-agent"
                )
            } else {
                format!(
                    "node `{name}` is not reachable: this control plane serves no remote agents \
                     ([grpc])"
                )
            })
        })
    }

    /// The node a node-level operation (host metrics, health, shedding) goes
    /// to: `node` when given, otherwise the default node (the local node, or
    /// the only node).
    ///
    /// # Errors
    ///
    /// [`Self::named_node`]'s errors; without `node`, `BadRequest` ("specify
    /// a node") with several remote nodes and no local one, `Unavailable`
    /// without nodes.
    pub(super) async fn node_target(&self, node: Option<&str>) -> Result<DirectoryEntry, AppError> {
        match node {
            Some(name) => self.named_node(name).await,
            None => self.target(),
        }
    }

    /// The nodes of `service` an operation targets: with `node`, that node
    /// only (it must be one the service is placed on); otherwise every node
    /// it is placed on. Also returns how many nodes it is placed on.
    ///
    /// # Errors
    ///
    /// Placement errors (`409`), `Unavailable` when a selected node is not
    /// reachable by this process, `Conflict` when `node` is not one of the
    /// service's nodes, and [`Self::named_node`]'s errors.
    pub(super) async fn select_nodes(
        &self,
        service: &Service,
        node: Option<&str>,
    ) -> Result<(Vec<DirectoryEntry>, usize), AppError> {
        let views = self.node_views().await?;
        let ids = placed(service, &views)?;
        let selected = match node {
            None => ids
                .iter()
                .map(|id| self.entry(*id, &views))
                .collect::<Result<_, _>>()?,
            Some(name) => {
                let entry = self.named_node(name).await?;
                if !ids.contains(&entry.id) {
                    return Err(not_placed(service, &entry.name));
                }
                vec![entry]
            }
        };
        Ok((selected, ids.len()))
    }

    /// The one node a read of `service` (metrics, health) asks: `node` when
    /// given, otherwise the only node the service is placed on.
    ///
    /// # Errors
    ///
    /// `BadRequest` ("specify a node") when the service runs on several nodes
    /// and `node` is not given, and [`Self::select_nodes`]'s errors.
    pub(super) async fn service_node(
        &self,
        service: &Service,
        node: Option<&str>,
    ) -> Result<DirectoryEntry, AppError> {
        if node.is_none() {
            let views = self.node_views().await?;
            let ids = placed(service, &views)?;
            if ids.len() > 1 {
                return Err(several_nodes(service, &ids, &views));
            }
        }
        let (mut nodes, _) = self.select_nodes(service, node).await?;
        nodes
            .pop()
            .ok_or_else(|| AppError::Internal(format!("no node selected for {}", service.name)))
    }

    /// Each placed node's view of `service`, by node name: the nodes are
    /// asked for their health and shedding state at once (best effort, each
    /// bounded by the query timeout). Empty when the placement selects no
    /// node.
    ///
    /// # Errors
    ///
    /// Persistence failures.
    pub async fn instances(&self, service: &Service) -> Result<Vec<ServiceInstance>, AppError> {
        let views = self.node_views().await?;
        let ids: BTreeSet<NodeId> = placed_or_none(service, &views);
        let asks = views
            .iter()
            .filter(|view| ids.contains(&view.id))
            .map(|view| self.instance(view, service));
        Ok(join_all(asks).await)
    }

    async fn instance(&self, view: &NodeView, service: &Service) -> ServiceInstance {
        let offline = ServiceInstance {
            node: view.name.clone(),
            state: InstanceState::Offline,
            health: None,
        };
        let Some(entry) = self.fleet.get(view.id) else {
            return offline;
        };
        if !entry.agent.is_connected() {
            return offline;
        }
        let (health, shedding) = tokio::join!(entry.agent.health(), entry.agent.shedding());
        let shed = shedding
            .as_ref()
            .is_ok_and(|status| status.state.shed.iter().any(|e| e.service.id == service.id));
        let watched: Option<&ServiceHealth> = health
            .as_ref()
            .ok()
            .and_then(|list| list.iter().find(|h| h.service.id == service.id));
        let state = if shed {
            InstanceState::Shed
        } else if watched.is_some() {
            InstanceState::Running
        } else if health.is_ok() || shedding.is_ok() {
            InstanceState::Unmonitored
        } else {
            InstanceState::Unknown
        };
        ServiceInstance {
            node: view.name.clone(),
            state,
            health: watched.map(|h| h.state),
        }
    }
}

/// `node` is not one of the nodes `service` is placed on.
fn not_placed(service: &Service, node: &NodeName) -> AppError {
    AppError::Conflict(format!(
        "service `{}` is not placed on node `{node}`",
        service.name
    ))
}

/// A read of `service` needs one node and it runs on several.
fn several_nodes(service: &Service, ids: &[NodeId], views: &[NodeView]) -> AppError {
    let names: Vec<&str> = views
        .iter()
        .filter(|view| ids.contains(&view.id))
        .map(|view| view.name.as_str())
        .collect();
    AppError::BadRequest(format!(
        "service `{}` runs on {} nodes ({}): specify a node",
        service.name,
        names.len(),
        names.join(", ")
    ))
}
