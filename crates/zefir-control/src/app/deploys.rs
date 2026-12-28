//! Deployments: rollouts across the nodes of a service, rollback, history and
//! crash recovery.

use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::sync::Arc;

use serde::Deserialize;
use tracing::{error, info, warn};
use zefir_agent::{AgentError, DeployRequest, ServiceDefinition};
use zefir_domain::monitor::ServiceRef;
use zefir_domain::ports::{Clock, DeploymentRepository, RepositoryError};
use zefir_domain::{
    DeployTrigger, Deployment, DeploymentEvent, DeploymentId, DeploymentStatus, DesiredState,
    ImageRef, NodeId, NodeName, NodeTag, PlacementTargets, Project, RegistryAuth, Release,
    ReleaseId, RolloutId, RolloutStatus, Service, ServiceId, ValidationError, resolve,
};

use super::placement::check_path_routing;
use super::{AppError, ControlPlane};
use crate::fleet::DirectoryEntry;

/// The error of a deployment whose node had no session when it was queued
/// (decision 3 of plan 0002): it fails at once, the other nodes proceed.
pub const NODE_OFFLINE: &str = "node offline";

/// The `targets` of a deploy, rollback or deploy webhook body: they keep
/// only some of the nodes the service is placed on and never add one, so a
/// leaked webhook secret (or a mistyped deploy) cannot push the workload onto
/// other nodes.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeployTargets {
    /// When not empty, only the nodes with one of these names.
    #[serde(default)]
    pub nodes: Vec<String>,
    /// When not empty, only the nodes that carry all of these tags.
    #[serde(default)]
    pub tags: Vec<String>,
}

impl DeployTargets {
    /// The validated [`PlacementTargets`].
    ///
    /// # Errors
    ///
    /// An invalid node name or tag.
    pub fn parse(&self) -> Result<PlacementTargets, ValidationError> {
        Ok(PlacementTargets {
            nodes: self
                .nodes
                .iter()
                .map(|name| NodeName::new(name.as_str()))
                .collect::<Result<_, _>>()?,
            tags: self
                .tags
                .iter()
                .map(|tag| NodeTag::new(tag.as_str()))
                .collect::<Result<_, _>>()?,
        })
    }

    /// [`Self::parse`] of optional targets; `None` selects every placed node.
    ///
    /// # Errors
    ///
    /// An invalid node name or tag.
    pub fn parse_optional(targets: Option<&Self>) -> Result<PlacementTargets, ValidationError> {
        targets
            .map(Self::parse)
            .transpose()
            .map(Option::unwrap_or_default)
    }
}

/// One deploy or rollback of a release to the nodes of a service: one
/// [`Deployment`] per node, all sharing [`Deployment::rollout_id`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rollout {
    /// Identifier.
    pub id: RolloutId,
    /// Its deployments, by node name (a rollout queued by
    /// [`ControlPlane::deploy`] has at least one).
    pub deployments: Vec<NodeDeployment>,
}

/// A deployment of a [`Rollout`] and the node it runs on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeDeployment {
    /// The deployment.
    pub deployment: Deployment,
    /// The name of its node, `None` for a deployment recorded without one.
    pub node: Option<NodeName>,
}

impl Rollout {
    /// The status of the rollout, aggregated from its deployments
    /// ([`RolloutStatus::aggregate`]).
    #[must_use]
    pub fn status(&self) -> RolloutStatus {
        RolloutStatus::aggregate(self.deployments.iter().map(|d| d.deployment.status))
    }

    /// The deployment on the first node (by name): the one the deploy
    /// response describes at its top level.
    #[must_use]
    pub fn first(&self) -> Option<&Deployment> {
        self.deployments.first().map(|d| &d.deployment)
    }
}

/// Marks a queued deployment whose command never reached its node as failed
/// ([`NODE_OFFLINE`]), with its `failed` event. Returns the failed deployment,
/// `None` if it is unknown or no longer queued (nothing is changed then).
async fn fail_offline(
    deployments: &dyn DeploymentRepository,
    clock: &dyn Clock,
    id: DeploymentId,
    node: &NodeName,
) -> Result<Option<Deployment>, RepositoryError> {
    let Some(mut deployment) = deployments.get(id).await? else {
        return Ok(None);
    };
    if deployment.status != DeploymentStatus::Queued {
        return Ok(None);
    }
    // Like a deployment queued on an offline node: straight from `queued` to
    // `failed`, since nothing started (no rollback to go through).
    let now = clock.now();
    deployment.status = DeploymentStatus::Failed;
    deployment.finished_at = Some(now);
    deployment.error = Some(NODE_OFFLINE.to_owned());
    deployments.update(&deployment).await?;
    deployments
        .append_event(&DeploymentEvent {
            deployment_id: id,
            status: DeploymentStatus::Failed,
            message: format!("node {node} is offline"),
            output: None,
            at: now,
        })
        .await?;
    Ok(Some(deployment))
}

/// A node a rollout deploys to, and whether it can be reached now.
struct Target {
    node: DirectoryEntry,
    online: bool,
}

impl ControlPlane {
    /// Queues a deployment of `image` on every node the service is placed on
    /// and returns the rollout. Deployments run in the background; follow
    /// them with [`Self::rollout`], [`Self::deployment`] and
    /// [`Self::deployment_events`]. A node that is offline gets a deployment
    /// that fails at once ([`NODE_OFFLINE`]); the others proceed.
    ///
    /// # Errors
    ///
    /// `NotFound` service, `Invalid` image or definition (for example a referenced
    /// secret that is not set), `Conflict` if a deployment of the service is
    /// still running on one of the reachable nodes, if the service is shed on
    /// one of them, if it has a domain with a path and one of them runs an agent
    /// too old for it, or if the placement selects no node (`409` "set a
    /// placement" for an unplaced service on a fleet without a default node),
    /// `Unavailable` without nodes or when a placed node is not reachable by
    /// this process.
    pub async fn deploy(
        &self,
        project: &str,
        service: &str,
        image: &str,
        trigger: DeployTrigger,
    ) -> Result<Rollout, AppError> {
        self.deploy_to(project, service, image, trigger, &PlacementTargets::all())
            .await
    }

    /// [`Self::deploy`] on the placed nodes `targets` keeps (a deploy body's
    /// or webhook's `targets`): they narrow the placement and never widen it.
    ///
    /// # Errors
    ///
    /// The errors of [`Self::deploy`]; `Conflict` when the targets select
    /// none of the placed nodes.
    pub async fn deploy_to(
        &self,
        project: &str,
        service: &str,
        image: &str,
        trigger: DeployTrigger,
        targets: &PlacementTargets,
    ) -> Result<Rollout, AppError> {
        let image = ImageRef::new(image)?;
        let (project, service) = self.find_service(project, service).await?;
        self.queue_image(project, service, image, trigger, targets)
            .await
    }

    /// Redeploys a previous release (by default the one before the current
    /// release), pinned to the digest it ran with, on every node the service
    /// is placed on.
    ///
    /// # Errors
    ///
    /// `NotFound` service or release, `Conflict` if there is no previous release,
    /// and the errors of [`Self::deploy`].
    pub async fn rollback(
        &self,
        project: &str,
        service: &str,
        release: Option<ReleaseId>,
    ) -> Result<Rollout, AppError> {
        self.rollback_to(project, service, release, &PlacementTargets::all())
            .await
    }

    /// [`Self::rollback`] on the placed nodes `targets` keeps (narrowing only,
    /// like [`Self::deploy_to`]).
    ///
    /// # Errors
    ///
    /// The errors of [`Self::rollback`]; `Conflict` when the targets select
    /// none of the placed nodes.
    pub async fn rollback_to(
        &self,
        project: &str,
        service: &str,
        release: Option<ReleaseId>,
        targets: &PlacementTargets,
    ) -> Result<Rollout, AppError> {
        let (project, service) = self.find_service(project, service).await?;
        let deployed = self
            .repos
            .releases
            .list_deployed(service.id, self.options.retained_releases)
            .await?;
        let target = match release {
            Some(id) => deployed.into_iter().find(|r| r.id == id).ok_or_else(|| {
                AppError::NotFound(format!(
                    "release `{id}` among the last {} deployed releases",
                    self.options.retained_releases
                ))
            })?,
            None => deployed.into_iter().nth(1).ok_or_else(|| {
                AppError::Conflict(format!(
                    "service `{}` has no previous release",
                    service.name
                ))
            })?,
        };
        self.queue(
            project,
            service,
            target,
            false,
            DeployTrigger::Rollback,
            targets,
        )
        .await
    }

    /// Queues a new release of `image` on the nodes the placement selects,
    /// narrowed by `targets` (never widened).
    pub(super) async fn queue_image(
        &self,
        project: Project,
        service: Service,
        image: ImageRef,
        trigger: DeployTrigger,
        targets: &PlacementTargets,
    ) -> Result<Rollout, AppError> {
        let release = Release::new(ReleaseId::generate(), service.id, image, self.clock.now());
        self.queue(project, service, release, true, trigger, targets)
            .await
    }

    /// Queues a new release of a locally built image: `tag` as its image,
    /// pinned to `image_id` (its digest), on every placed node.
    pub(super) async fn queue_pinned(
        &self,
        project: Project,
        service: Service,
        tag: ImageRef,
        image_id: ImageRef,
        trigger: DeployTrigger,
    ) -> Result<Rollout, AppError> {
        let mut release = Release::new(ReleaseId::generate(), service.id, tag, self.clock.now());
        release.digest = Some(image_id);
        self.queue(
            project,
            service,
            release,
            true,
            trigger,
            &PlacementTargets::all(),
        )
        .await
    }

    async fn queue(
        &self,
        project: Project,
        mut service: Service,
        release: Release,
        new_release: bool,
        trigger: DeployTrigger,
        targets: &PlacementTargets,
    ) -> Result<Rollout, AppError> {
        let targets = self.rollout_targets(&service, targets).await?;
        self.check_rollout_locks(&service, &targets).await?;

        // Deploying records the image as the service's intent and implies running.
        let now = self.clock.now();
        if new_release {
            service.image = release.image.clone();
        }
        service.desired_state = DesiredState::Running;
        service.updated_at = now;
        let definition = self.definition(project, service.clone()).await?;
        definition.validate()?;
        if definition.domains.iter().any(|d| d.path.is_some()) {
            check_path_routing(targets.iter().map(|target| &target.node))?;
        }
        // Opened once per rollout, before anything is recorded: a credential
        // that does not open fails the request and changes nothing.
        let registry_auth = self.registry_auth(release.pinned_image()).await?;

        if new_release {
            self.repos.releases.insert(&release).await?;
        }
        let rollout = RolloutId::generate();
        let deployments: Vec<Deployment> = targets
            .iter()
            .map(|target| {
                let mut deployment = Deployment {
                    id: DeploymentId::generate(),
                    service_id: service.id,
                    release_id: release.id,
                    node_id: Some(target.node.id),
                    rollout_id: Some(rollout),
                    status: DeploymentStatus::Queued,
                    trigger,
                    started_at: now,
                    finished_at: None,
                    error: None,
                };
                if !target.online {
                    deployment.status = DeploymentStatus::Failed;
                    deployment.finished_at = Some(now);
                    deployment.error = Some(NODE_OFFLINE.to_owned());
                }
                deployment
            })
            .collect();
        // All or none: a node locked meanwhile refuses the whole rollout.
        self.repos.deployments.insert_all(&deployments).await?;
        self.repos.services.update(&service).await?;
        self.record_queued(&deployments, &targets, &release).await?;
        info!(rollout = %rollout, service = %service.name, trigger = %trigger, nodes = targets.len(), "rollout queued");
        self.dispatch(
            &deployments,
            &targets,
            &release,
            &definition,
            registry_auth.as_ref(),
        )
        .await?;
        Ok(Rollout {
            id: rollout,
            deployments: deployments
                .into_iter()
                .zip(targets)
                .map(|(deployment, target)| NodeDeployment {
                    deployment,
                    node: Some(target.node.name),
                })
                .collect(),
        })
    }

    /// Records the first events of a rollout's deployments: queued, and
    /// failed at once on an offline node.
    async fn record_queued(
        &self,
        deployments: &[Deployment],
        targets: &[Target],
        release: &Release,
    ) -> Result<(), AppError> {
        for (deployment, target) in deployments.iter().zip(targets) {
            self.repos
                .deployments
                .append_event(&DeploymentEvent {
                    deployment_id: deployment.id,
                    status: DeploymentStatus::Queued,
                    message: format!(
                        "{} deployment of {} queued on node {}",
                        deployment.trigger,
                        release.pinned_image(),
                        target.node.name
                    ),
                    output: None,
                    at: deployment.started_at,
                })
                .await?;
            if !target.online {
                self.repos
                    .deployments
                    .append_event(&DeploymentEvent {
                        deployment_id: deployment.id,
                        status: DeploymentStatus::Failed,
                        message: format!("node {} is offline", target.node.name),
                        output: None,
                        at: deployment.started_at,
                    })
                    .await?;
            }
        }
        Ok(())
    }

    /// Runs each deployment of a rollout on its node in the background, and
    /// alerts the failures of offline nodes now. Every alert names its node.
    async fn dispatch(
        &self,
        deployments: &[Deployment],
        targets: &[Target],
        release: &Release,
        definition: &ServiceDefinition,
        registry_auth: Option<&RegistryAuth>,
    ) -> Result<(), AppError> {
        let service_id = definition.service.id;
        // A failure rolls back to the live release, if there is one.
        let rolled_back = !self
            .repos
            .releases
            .list_deployed(service_id, 1)
            .await?
            .is_empty();
        let service_ref = ServiceRef {
            id: service_id,
            project: definition.project.name.clone(),
            name: definition.service.name.clone(),
        };
        for (deployment, target) in deployments.iter().zip(targets) {
            if !target.online {
                warn!(deployment = %deployment.id, node = %target.node.name, "node offline: deployment failed");
                if let Some(hub) = &self.monitoring {
                    hub.deploy_failed_on(
                        Some(&target.node.name),
                        &service_ref,
                        deployment,
                        rolled_back,
                    )
                    .await;
                }
                continue;
            }
            let request = DeployRequest {
                deployment: deployment.clone(),
                release: release.clone(),
                definition: definition.clone(),
                registry_auth: registry_auth.cloned(),
            };
            // A remote node reports its outcome as snapshots, and the progress
            // sink raises its alert; only the local node's is raised here (and
            // a remote one's whose command never reached it).
            let hub = self.monitoring.clone();
            let local = target.node.local;
            let agent = target.node.agent.clone();
            let node = target.node.name.clone();
            let service_ref = service_ref.clone();
            let deployments = Arc::clone(&self.repos.deployments);
            let clock = Arc::clone(&self.clock);
            self.spawn(async move {
                let id = request.deployment.id;
                match agent.deploy(request).await {
                    Ok(done) => {
                        info!(deployment = %id, node = %node, status = %done.status, "deployment finished");
                        if done.status == DeploymentStatus::Failed
                            && local
                            && let Some(hub) = hub
                        {
                            hub.deploy_failed_on(Some(&node), &service_ref, &done, rolled_back)
                                .await;
                        }
                    }
                    Err(AgentError::Offline(reason)) => {
                        // The session dropped before the command could be sent:
                        // nothing ran, so the deployment fails like one queued
                        // on an offline node and releases the node's lock.
                        warn!(deployment = %id, node = %node, reason = %reason, "node offline: deployment failed");
                        match fail_offline(deployments.as_ref(), clock.as_ref(), id, &node).await {
                            Ok(Some(failed)) => {
                                if let Some(hub) = hub {
                                    hub.deploy_failed_on(
                                        Some(&node),
                                        &service_ref,
                                        &failed,
                                        rolled_back,
                                    )
                                    .await;
                                }
                            }
                            Ok(None) => {}
                            Err(err) => {
                                error!(deployment = %id, node = %node, error = %err, "could not record the failed deployment");
                            }
                        }
                    }
                    Err(err) => {
                        error!(deployment = %id, node = %node, error = %err, "deployment could not run");
                    }
                }
            });
        }
        Ok(())
    }

    /// The nodes a rollout of `service` deploys to, by name: the nodes it is
    /// placed on, narrowed by `targets`.
    ///
    /// # Errors
    ///
    /// Placement errors, `Unavailable` when a selected node is not reachable
    /// by this process (a remote node while no `[grpc]` listener serves remote
    /// agents).
    async fn rollout_targets(
        &self,
        service: &Service,
        targets: &PlacementTargets,
    ) -> Result<Vec<Target>, AppError> {
        let views = self.node_views().await?;
        resolve(service.placement.as_ref(), targets, &views)?
            .into_iter()
            .map(|id| {
                let node = self.entry(id, &views)?;
                let online = node.agent.is_connected();
                Ok(Target { node, online })
            })
            .collect()
    }

    /// The per-(service, node) deploy lock, checked before anything is
    /// written: a reachable node must neither run a deployment of the
    /// service nor have shed it. Offline nodes are not checked: their
    /// deployment fails at once and takes no lock.
    async fn check_rollout_locks(
        &self,
        service: &Service,
        targets: &[Target],
    ) -> Result<(), AppError> {
        let active: HashMap<Option<NodeId>, Deployment> = self
            .repos
            .deployments
            .list_active()
            .await?
            .into_iter()
            .filter(|d| d.service_id == service.id)
            .map(|d| (d.node_id, d))
            .collect();
        for target in targets.iter().filter(|target| target.online) {
            if let Some(active) = active.get(&Some(target.node.id)) {
                return Err(AppError::Conflict(format!(
                    "deployment {} of `{}` is still {} on node `{}`",
                    active.id, service.name, active.status, target.node.name
                )));
            }
            // The agent owns the shed list: deploying a shed service would
            // either resurrect it behind shedding's back or silently not run it.
            if self
                .shed_ids(std::slice::from_ref(&target.node))
                .await
                .contains(&service.id)
            {
                return Err(AppError::Conflict(format!(
                    "service `{}` is shed on node `{}` to protect it; start it or release \
                     shedding first",
                    service.name, target.node.name
                )));
            }
        }
        Ok(())
    }

    /// A rollout and the release it rolls out, with the service it belongs
    /// to.
    ///
    /// # Errors
    ///
    /// `NotFound` when no deployment belongs to `id` or its service was
    /// deleted.
    pub async fn rollout(&self, id: RolloutId) -> Result<(Rollout, Release, ServiceRef), AppError> {
        let deployments = self.repos.deployments.list_by_rollout(id).await?;
        let not_found = || AppError::NotFound(format!("rollout `{id}`"));
        let first = deployments.first().ok_or_else(not_found)?;
        let service = self
            .service_ref(first.service_id)
            .await?
            .ok_or_else(not_found)?;
        let release = self
            .repos
            .releases
            .get(first.release_id)
            .await?
            .ok_or_else(|| AppError::Internal(format!("release of rollout {id} missing")))?;
        let names = self.node_names().await?;
        let mut deployments: Vec<NodeDeployment> = deployments
            .into_iter()
            .map(|deployment| NodeDeployment {
                node: deployment
                    .node_id
                    .and_then(|node| names.get(&node).cloned()),
                deployment,
            })
            .collect();
        deployments.sort_by(|a, b| a.node.cmp(&b.node));
        Ok((Rollout { id, deployments }, release, service))
    }

    /// The name of every registered node (revoked ones included), by id, to
    /// name the node of a deployment.
    ///
    /// # Errors
    ///
    /// Persistence failures.
    pub async fn node_names(&self) -> Result<HashMap<NodeId, NodeName>, AppError> {
        Ok(self
            .repos
            .nodes
            .list()
            .await?
            .into_iter()
            .map(|record| (record.node.id, record.node.name))
            .collect())
    }

    /// The last `limit` deployments of a service, most recent first.
    ///
    /// # Errors
    ///
    /// `NotFound` service.
    pub async fn deployments(
        &self,
        project: &str,
        service: &str,
        limit: usize,
    ) -> Result<Vec<Deployment>, AppError> {
        let (_, service) = self.find_service(project, service).await?;
        Ok(self
            .repos
            .deployments
            .list_by_service(service.id, limit)
            .await?)
    }

    /// The last `limit` deployments of every service, most recent first, each
    /// with the service it belongs to.
    ///
    /// # Errors
    ///
    /// Persistence failures.
    pub async fn recent_deployments(
        &self,
        limit: usize,
    ) -> Result<Vec<(Deployment, ServiceRef)>, AppError> {
        let deployments = self.repos.deployments.list_recent(limit).await?;
        let mut services: HashMap<ServiceId, Option<ServiceRef>> = HashMap::new();
        let mut recent = Vec::with_capacity(deployments.len());
        for deployment in deployments {
            let id = deployment.service_id;
            let service = match services.entry(id) {
                Entry::Occupied(known) => known.into_mut(),
                Entry::Vacant(slot) => slot.insert(self.service_ref(id).await?),
            };
            // Deployments are deleted with their service; one deleted meanwhile
            // is skipped.
            if let Some(service) = service {
                recent.push((deployment, service.clone()));
            }
        }
        Ok(recent)
    }

    /// The names of a service, `None` if it no longer exists.
    async fn service_ref(&self, id: ServiceId) -> Result<Option<ServiceRef>, AppError> {
        let Some(service) = self.repos.services.get(id).await? else {
            return Ok(None);
        };
        Ok(self
            .repos
            .projects
            .get(service.project_id)
            .await?
            .map(|project| ServiceRef {
                id,
                project: project.name,
                name: service.name,
            }))
    }

    /// A deployment and the release it rolls out.
    ///
    /// # Errors
    ///
    /// `NotFound`.
    pub async fn deployment(&self, id: DeploymentId) -> Result<(Deployment, Release), AppError> {
        let deployment = self
            .repos
            .deployments
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("deployment `{id}`")))?;
        let release = self
            .repos
            .releases
            .get(deployment.release_id)
            .await?
            .ok_or_else(|| AppError::Internal(format!("release of deployment {id} missing")))?;
        Ok((deployment, release))
    }

    /// The progress events of a deployment.
    ///
    /// # Errors
    ///
    /// `NotFound`.
    pub async fn deployment_events(
        &self,
        id: DeploymentId,
    ) -> Result<Vec<DeploymentEvent>, AppError> {
        self.deployment(id).await?;
        Ok(self.repos.deployments.events(id).await?)
    }

    /// The rollback targets of a service: its last deployed releases, most recent
    /// (live) first.
    ///
    /// # Errors
    ///
    /// `NotFound` service.
    pub async fn releases(&self, project: &str, service: &str) -> Result<Vec<Release>, AppError> {
        let (_, service) = self.find_service(project, service).await?;
        Ok(self
            .repos
            .releases
            .list_deployed(service.id, self.options.retained_releases)
            .await?)
    }

    /// Cleans up the local node's deployments interrupted by a restart. Call once
    /// at startup, after [`Self::start_fleet`] and before serving requests.
    ///
    /// Remote nodes recover their own deployments and report them through their
    /// outbox, so their active deployments are left alone.
    ///
    /// # Errors
    ///
    /// Persistence failures listing deployments. Failures to recover a single
    /// deployment are logged and skipped.
    pub async fn recover(&self) -> Result<usize, AppError> {
        let Some(local) = self.fleet.local() else {
            return Ok(0);
        };
        let agent = local.agent.clone();
        let active: Vec<_> = self
            .repos
            .deployments
            .list_active()
            .await?
            .into_iter()
            .filter(|d| d.node_id == Some(local.id))
            .collect();
        let count = active.len();
        for deployment in active {
            let id = deployment.id;
            let result = async {
                let service = self
                    .repos
                    .services
                    .get(deployment.service_id)
                    .await?
                    .ok_or_else(|| AppError::NotFound(format!("service of deployment {id}")))?;
                let project = self
                    .repos
                    .projects
                    .get(service.project_id)
                    .await?
                    .ok_or_else(|| AppError::NotFound(format!("project of deployment {id}")))?;
                let service_ref = ServiceRef {
                    id: service.id,
                    project: project.name.clone(),
                    name: service.name.clone(),
                };
                let definition = self.definition(project, service).await?;
                let done = agent.recover(deployment, definition).await?;
                if done.status == DeploymentStatus::Failed
                    && let Some(hub) = &self.monitoring
                {
                    hub.deploy_failed_on(Some(&local.name), &service_ref, &done, true)
                        .await;
                }
                Ok::<_, AppError>(done)
            }
            .await;
            match result {
                Ok(done) => info!(deployment = %id, status = %done.status, "recovered deployment"),
                Err(err) => warn!(deployment = %id, error = %err, "could not recover deployment"),
            }
        }
        Ok(count)
    }
}
