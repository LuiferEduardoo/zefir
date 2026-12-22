//! Deployments: queueing, rollback, history and crash recovery.

use std::collections::HashMap;
use std::collections::hash_map::Entry;

use tracing::{error, info, warn};
use zefir_agent::DeployRequest;
use zefir_domain::monitor::ServiceRef;
use zefir_domain::{
    DeployTrigger, Deployment, DeploymentEvent, DeploymentId, DeploymentStatus, DesiredState,
    ImageRef, Project, Release, ReleaseId, Service, ServiceId,
};

use super::{AppError, ControlPlane};
use crate::fleet::DirectoryEntry;

impl ControlPlane {
    /// Queues a deployment of `image` and returns it (`queued`). The deployment runs
    /// in the background; follow it with [`Self::deployment`] and
    /// [`Self::deployment_events`].
    ///
    /// # Errors
    ///
    /// `NotFound` service, `Invalid` image or definition (for example a referenced
    /// secret that is not set), `Conflict` if a deployment is already running or
    /// the placement does not select exactly one node (`409` "set a placement"
    /// for an unplaced service on a fleet without a default node),
    /// `Unavailable` without an agent.
    pub async fn deploy(
        &self,
        project: &str,
        service: &str,
        image: &str,
        trigger: DeployTrigger,
    ) -> Result<Deployment, AppError> {
        let image = ImageRef::new(image)?;
        let (project, service) = self.find_service(project, service).await?;
        self.queue_image(project, service, image, trigger).await
    }

    /// Redeploys a previous release (by default the one before the current
    /// release), pinned to the digest it ran with.
    ///
    /// # Errors
    ///
    /// `NotFound` service or release, `Conflict` if there is no previous release or
    /// a deployment is already running, `Unavailable` without an agent.
    pub async fn rollback(
        &self,
        project: &str,
        service: &str,
        release: Option<ReleaseId>,
    ) -> Result<Deployment, AppError> {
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
        self.queue(project, service, target, false, DeployTrigger::Rollback)
            .await
    }

    pub(super) async fn queue_image(
        &self,
        project: Project,
        service: Service,
        image: ImageRef,
        trigger: DeployTrigger,
    ) -> Result<Deployment, AppError> {
        let release = Release::new(ReleaseId::generate(), service.id, image, self.clock.now());
        self.queue(project, service, release, true, trigger).await
    }

    async fn queue(
        &self,
        project: Project,
        mut service: Service,
        release: Release,
        new_release: bool,
        trigger: DeployTrigger,
    ) -> Result<Deployment, AppError> {
        let target = self.deploy_target(&service).await?;
        if let Some(active) = self
            .repos
            .deployments
            .list_by_service(service.id, 1)
            .await?
            .into_iter()
            .find(|d| d.status.is_active())
        {
            return Err(AppError::Conflict(format!(
                "deployment {} of `{}` is still {}",
                active.id, service.name, active.status
            )));
        }

        // Deploying records the image as the service's intent and implies running.
        let now = self.clock.now();
        if new_release {
            service.image = release.image.clone();
        }
        service.desired_state = DesiredState::Running;
        service.updated_at = now;
        let definition = self.definition(project, service.clone()).await?;
        definition.validate()?;

        if new_release {
            self.repos.releases.insert(&release).await?;
        }
        let deployment = Deployment {
            id: DeploymentId::generate(),
            service_id: service.id,
            release_id: release.id,
            node_id: Some(target.id),
            status: DeploymentStatus::Queued,
            trigger,
            started_at: now,
            finished_at: None,
            error: None,
        };
        self.repos.deployments.insert(&deployment).await?;
        self.repos.services.update(&service).await?;
        self.repos
            .deployments
            .append_event(&DeploymentEvent {
                deployment_id: deployment.id,
                status: DeploymentStatus::Queued,
                message: format!("{trigger} deployment of {} queued", release.pinned_image()),
                at: now,
            })
            .await?;
        info!(deployment = %deployment.id, service = %service.name, trigger = %trigger, "deployment queued");

        let request = DeployRequest {
            deployment: deployment.clone(),
            release,
            definition,
        };
        // A failure rolls back to the live release, if there is one.
        let rolled_back = !self
            .repos
            .releases
            .list_deployed(service.id, 1)
            .await?
            .is_empty();
        let service_ref = ServiceRef {
            id: service.id,
            project: request.definition.project.name.clone(),
            name: service.name.clone(),
        };
        // A remote node reports its outcome as snapshots, and the progress sink
        // raises its alert; only the local node's is raised here.
        let hub = self.monitoring.clone().filter(|_| target.local);
        let agent = target.agent;
        self.spawn(async move {
            let id = request.deployment.id;
            match agent.deploy(request).await {
                Ok(done) => {
                    info!(deployment = %id, status = %done.status, "deployment finished");
                    if done.status == DeploymentStatus::Failed
                        && let Some(hub) = hub
                    {
                        hub.deploy_failed(&service_ref, &done, rolled_back).await;
                    }
                }
                Err(err) => error!(deployment = %id, error = %err, "deployment could not run"),
            }
        });
        Ok(deployment)
    }

    /// The node a deployment of `service` runs on: the single node it is
    /// placed on, which must not have shed it.
    async fn deploy_target(&self, service: &Service) -> Result<DirectoryEntry, AppError> {
        let target = match self.service_nodes(service).await?.as_slice() {
            [only] => only.clone(),
            several => {
                return Err(AppError::Conflict(format!(
                    "service `{}` is placed on {} nodes; deploying to several nodes is not \
                     supported yet",
                    service.name,
                    several.len()
                )));
            }
        };
        // The agent owns the shed list: deploying a shed service would either
        // resurrect it behind shedding's back or silently not run it.
        if self
            .shed_ids(std::slice::from_ref(&target))
            .await
            .contains(&service.id)
        {
            return Err(AppError::Conflict(format!(
                "service `{}` is shed to protect the node; start it or release shedding first",
                service.name
            )));
        }
        Ok(target)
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
        let agent = local.agent;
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
                    hub.deploy_failed(&service_ref, &done, true).await;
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
