//! Creating a whole project at once: its services with their secrets, all or
//! nothing, then their deployment in dependency order in the background.
//! Shared by the service catalog and other features that create projects.

use std::sync::Arc;
use std::time::Duration;

use tracing::{info, warn};
use zefir_domain::{
    DeployTrigger, Project, RolloutId, RolloutStatus, SecretValue, Service, ServiceConnection,
    ServiceDomain,
};

use super::{AppError, ControlPlane, ProjectInput, SecretTarget, ServiceInput};

/// How long the background deployment of one dependency level may take
/// before the remaining levels are given up.
const LEVEL_TIMEOUT: Duration = Duration::from_mins(30);
/// Interval between two checks of a level's rollouts.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// A project to create with its services.
pub(super) struct Stack {
    /// The project; it must not exist.
    pub project: ProjectInput,
    /// Its services, created in this order.
    pub services: Vec<StackService>,
}

/// A service of a [`Stack`].
pub(super) struct StackService {
    /// The service, as in the body of its creation. Its name is required.
    pub input: ServiceInput,
    /// Its secrets in plaintext, sealed once the service exists.
    pub secrets: Vec<(String, SecretValue)>,
    /// How clients connect to it, and the full URL for the project secret
    /// [`ServiceConnection::url_secret`] names.
    pub connection: Option<(ServiceConnection, SecretValue)>,
}

/// Services with their domains.
pub(super) type CreatedServices = Vec<(Service, Vec<ServiceDomain>)>;

impl ControlPlane {
    /// Creates a new project with its services and secrets. Nothing is left
    /// behind on failure: if any service cannot be created, the project is
    /// deleted again. Nothing is deployed yet
    /// ([`Self::spawn_stack_deployment`]).
    ///
    /// # Errors
    ///
    /// The errors of creating a project, a service or a secret; `Unavailable`,
    /// with its name, if the project could not be deleted again.
    pub(super) async fn create_stack(
        &self,
        stack: Stack,
    ) -> Result<(Project, CreatedServices), AppError> {
        let project = self.create_project(stack.project).await?;
        let name = project.name.as_str();
        match self.create_stack_services(name, stack.services).await {
            Ok(services) => Ok((project, services)),
            Err(err) => {
                if let Err(cleanup) = self.discard(&project).await {
                    warn!(project = name, error = %err, "could not create a project");
                    warn!(project = name, error = %cleanup, "could not delete a half-created project");
                    return Err(AppError::Unavailable(format!(
                        "the project could not be created, and project `{name}` was left behind \
                         because it could not be deleted either: delete it before trying again"
                    )));
                }
                Err(err)
            }
        }
    }

    /// Deletes a project this feature just created, and only that one: another
    /// may have its name by now.
    async fn discard(&self, project: &Project) -> Result<(), AppError> {
        match self.find_project(project.name.as_str()).await {
            Ok(found) if found.id == project.id => self.delete_project(found.name.as_str()).await,
            Ok(_) | Err(AppError::NotFound(_)) => Ok(()),
            Err(err) => Err(err),
        }
    }

    async fn create_stack_services(
        &self,
        project: &str,
        services: Vec<StackService>,
    ) -> Result<CreatedServices, AppError> {
        let mut created = Vec::new();
        for StackService {
            input,
            secrets,
            connection,
        } in services
        {
            let (mut service, domains) = self.create_service(project, input).await?;
            for (key, value) in secrets {
                self.set_secret(
                    SecretTarget::Service(project, service.name.as_str()),
                    &key,
                    value,
                )
                .await?;
            }
            if let Some((connection, url)) = connection {
                if let Some(key) = &connection.url_secret {
                    self.set_secret(SecretTarget::Project(project), key.as_str(), url)
                        .await?;
                }
                service.connection = Some(connection);
                self.repos.services.update(&service).await?;
            }
            created.push((service, domains));
        }
        Ok(created)
    }

    /// Deploys the services of a new project in the background, by levels: a
    /// level starts when every rollout of the previous one succeeded. A
    /// failure stops the chain and leaves the remaining services undeployed.
    pub(super) fn spawn_stack_deployment(
        self: &Arc<Self>,
        project: &Project,
        levels: Vec<Vec<String>>,
    ) {
        let app = Arc::clone(self);
        let name = project.name.to_string();
        self.spawn(async move { app.deploy_levels(&name, levels).await });
    }

    /// Deploys `levels` of services of `project` one level after the other.
    async fn deploy_levels(&self, project: &str, levels: Vec<Vec<String>>) {
        for level in levels {
            let mut rollouts = Vec::new();
            for service in &level {
                let image = match self.service(project, service).await {
                    Ok((service, _)) => service.image.to_string(),
                    Err(err) => {
                        warn!(project, service, error = %err, "deployment of the project stopped: service is gone");
                        return;
                    }
                };
                match self
                    .deploy(project, service, &image, DeployTrigger::Manual)
                    .await
                {
                    Ok(rollout) => rollouts.push((service.clone(), rollout.id)),
                    Err(err) => {
                        warn!(project, service, error = %err, "deployment of the project stopped: the deploy was refused");
                        return;
                    }
                }
            }
            for (service, rollout) in rollouts {
                match self.wait_rollout(rollout).await {
                    Some(RolloutStatus::Succeeded) => {}
                    Some(status) => {
                        warn!(project, service, %status, "deployment of the project stopped: services depending on it stay undeployed");
                        return;
                    }
                    None => {
                        warn!(
                            project,
                            service,
                            "deployment of the project stopped before the rollout finished"
                        );
                        return;
                    }
                }
            }
        }
        info!(project, "every service of the new project is deployed");
    }

    /// The final status of a rollout; `None` on timeout, shutdown or a
    /// lookup failure.
    async fn wait_rollout(&self, id: RolloutId) -> Option<RolloutStatus> {
        let deadline = tokio::time::Instant::now() + LEVEL_TIMEOUT;
        loop {
            let status = self.rollout(id).await.ok()?.0.status();
            if status.is_finished() {
                return Some(status);
            }
            if tokio::time::Instant::now() >= deadline {
                return None;
            }
            tokio::select! {
                () = self.shutdown.cancelled() => return None,
                () = tokio::time::sleep(POLL_INTERVAL) => {}
            }
        }
    }
}
