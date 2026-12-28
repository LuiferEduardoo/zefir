//! Projects, services and their domains.

use std::collections::{BTreeMap, BTreeSet};
use std::num::{NonZeroU16, NonZeroU32};
use std::time::Duration;

use serde::{Deserialize, Deserializer};
use tracing::{info, warn};
use zefir_agent::ServiceDefinition;
use zefir_domain::{
    BranchName, DeployStrategy, DesiredState, DisplayName, DomainId, EnvKey, Exposure, GitSource,
    Hostname, ImageRef, NodeId, NodeView, Placement, ProbeKind, ProbeSpec, Project, ProjectId,
    ProjectName, RepoPath, RepositoryName, RouteMatch, SecretRef, Service, ServiceDomain,
    ServiceId, ServiceName, Tier, ValidationError, Volume, build_repository,
};

use super::builds::SourceChange;
use super::placement::{check_path_routing, effective_placement, placed_or_none};
use super::{AppError, ControlPlane};
use crate::fleet::DirectoryEntry;

/// Body of `POST /projects`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectInput {
    /// Project name (slug).
    pub name: String,
    /// Optional label shown instead of the name.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Create the project network without egress.
    #[serde(default)]
    pub internal_network: bool,
}

/// Body of `PATCH /projects/{project}`: only the fields present change.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectUpdate {
    /// The new display name; `null` removes it (the name is shown again).
    #[serde(default)]
    pub display_name: DisplayNameInput,
}

/// The `display_name` field of a project update.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum DisplayNameInput {
    /// Absent: the current display name stays.
    #[default]
    Keep,
    /// `null`: no display name.
    Unset,
    /// A new display name (validated by [`DisplayName::new`]).
    Set(String),
}

impl<'de> Deserialize<'de> for DisplayNameInput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Option::<String>::deserialize(deserializer)?.map_or(Self::Unset, Self::Set))
    }
}

/// A readiness/health probe in a service body.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProbeInput {
    /// `http` or `tcp`.
    pub kind: String,
    /// Path for HTTP probes.
    pub path: Option<String>,
    /// Container port; defaults to the public port.
    pub port: Option<u16>,
    /// Interval between health checks, in milliseconds.
    pub interval_ms: Option<u64>,
    /// Per-probe timeout, in milliseconds.
    pub timeout_ms: Option<u64>,
    /// Consecutive successes to become healthy (deploy readiness threshold).
    pub healthy_threshold: Option<u32>,
    /// Consecutive failures to become unhealthy.
    pub unhealthy_threshold: Option<u32>,
}

/// Body of `POST /projects/{project}/services` and `PUT …/services/{service}` (a
/// full replacement).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServiceInput {
    /// Service name; required on creation, must match the path on update.
    pub name: Option<String>,
    /// Image to deploy by default. Optional for a service built from GitHub
    /// (it becomes `zefir-build/<project>/<service>`); empty keeps the current
    /// image on update.
    #[serde(default)]
    pub image: String,
    /// `critical`, `normal` (default) or `expendable`.
    pub tier: Option<String>,
    /// Container port served through Caddy; omit for internal services.
    pub port: Option<u16>,
    /// Plain environment variables. On update, `null` keeps the variable's
    /// current value, so a client can edit a service without knowing (or
    /// resending) every value.
    #[serde(default)]
    pub env: BTreeMap<String, Option<String>>,
    /// Keys of the secrets injected as environment variables.
    #[serde(default)]
    pub secrets: Vec<String>,
    /// Readiness/health probe.
    pub probe: Option<ProbeInput>,
    /// Grace period between `SIGTERM` and `SIGKILL`, in seconds (default 20).
    pub stop_grace_secs: Option<u64>,
    /// Migration command run before each deployment.
    pub migrate_cmd: Option<Vec<String>>,
    /// Command (argv) of the service's containers, replacing the image's
    /// `CMD`. Absent (or `null`) keeps the current command (none on
    /// creation), like `volumes`; `[]` removes it (the image's `CMD` runs).
    #[serde(default)]
    pub command: Option<Vec<String>>,
    /// Hostnames routed to the service (public services only).
    #[serde(default)]
    pub domains: Vec<String>,
    /// The nodes the service runs on.
    #[serde(default)]
    pub placement: PlacementInput,
    /// Storage mounted into the service's containers. Absent (or `null`) keeps
    /// the current volumes (none on creation), so a client that does not know
    /// about volumes never drops them; `[]` removes them all.
    #[serde(default)]
    pub volumes: Option<Vec<VolumeInput>>,
    /// `blue-green` (the default on creation) or `stop-first`. Absent (or
    /// `null`) keeps the current strategy, like `volumes`.
    #[serde(default)]
    pub deploy_strategy: Option<String>,
    /// Where the image comes from: absent keeps the current source, `null`
    /// or `{"type": "image"}` deploys images, `{"type": "github", …}` builds
    /// from a GitHub repository on the server (plan 0009).
    #[serde(default)]
    pub source: SourceInput,
}

/// The `source` field of a service body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum SourceInput {
    /// Absent: the current source stays (images on creation).
    #[default]
    Keep,
    /// `null` or `{"type": "image"}`.
    Image,
    /// `{"type": "github", …}`.
    Github(GitSourceInput),
}

/// A GitHub source in a service body.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GitSourceInput {
    /// Zefir's id of the GitHub App.
    pub app_id: String,
    /// GitHub's installation id.
    pub installation_id: u64,
    /// `owner/name`.
    pub repository: String,
    /// GitHub's repository id.
    pub repository_id: u64,
    /// The branch whose pushes are built.
    pub branch: String,
    /// The Dockerfile, relative to the repository root (default
    /// `Dockerfile` inside the context).
    #[serde(default)]
    pub dockerfile: Option<String>,
    /// The build context directory (default the repository root).
    #[serde(default)]
    pub context: Option<String>,
    /// Build arguments (plain configuration, never secrets).
    #[serde(default)]
    pub build_args: BTreeMap<String, String>,
    /// Keys of the secrets served to the build as BuildKit secrets.
    #[serde(default)]
    pub build_secrets: Vec<String>,
    /// Build and deploy every push (default `true`).
    #[serde(default)]
    pub auto_deploy: Option<bool>,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "lowercase", deny_unknown_fields)]
enum SourceBody {
    Image,
    Github(GitSourceInput),
}

impl<'de> Deserialize<'de> for SourceInput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(match Option::<SourceBody>::deserialize(deserializer)? {
            None | Some(SourceBody::Image) => Self::Image,
            Some(SourceBody::Github(source)) => Self::Github(source),
        })
    }
}

impl GitSourceInput {
    fn to_source(&self) -> Result<GitSource, ValidationError> {
        let context = match &self.context {
            Some(context) => RepoPath::new(context)?,
            None => RepoPath::root(),
        };
        let dockerfile = match &self.dockerfile {
            Some(path) => RepoPath::new(path)?,
            None if context.is_root() => RepoPath::new("Dockerfile")?,
            None => RepoPath::new(format!("{}/Dockerfile", context.as_str()))?,
        };
        let source = GitSource {
            app_id: self.app_id.parse()?,
            installation_id: self.installation_id,
            repository: RepositoryName::new(self.repository.trim())?,
            repository_id: self.repository_id,
            branch: BranchName::new(self.branch.trim())?,
            dockerfile,
            context,
            build_args: self
                .build_args
                .iter()
                .map(|(k, v)| Ok((EnvKey::new(k.as_str())?, v.clone())))
                .collect::<Result<_, ValidationError>>()?,
            build_secrets: self
                .build_secrets
                .iter()
                .map(|k| EnvKey::new(k.as_str()))
                .collect::<Result<_, _>>()?,
            auto_deploy: self.auto_deploy.unwrap_or(true),
        };
        source.validate()?;
        Ok(source)
    }
}

impl SourceInput {
    fn change(&self) -> Result<SourceChange, ValidationError> {
        Ok(match self {
            Self::Keep => SourceChange::Keep,
            Self::Image => SourceChange::Image,
            Self::Github(source) => SourceChange::Github(source.to_source()?),
        })
    }
}

/// One entry of a service body's `volumes`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeInput {
    /// A Docker volume name or, when it starts with `/`, a host path (bind
    /// mount).
    pub source: String,
    /// Absolute path inside the container.
    pub target: String,
    /// Mount read-only (default `false`).
    #[serde(default)]
    pub read_only: bool,
}

impl VolumeInput {
    fn to_volume(&self) -> Result<Volume, ValidationError> {
        Ok(Volume {
            source: self.source.parse()?,
            target: self.target.parse()?,
            read_only: self.read_only,
        })
    }
}

/// The `placement` field of a service body.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PlacementInput {
    /// Absent: the current placement stays (none on creation).
    #[default]
    Keep,
    /// `null`: no placement, the fleet's default node.
    Unset,
    /// `node:<name>` or `tags:<tag>,<tag>`.
    Set(String),
}

impl<'de> Deserialize<'de> for PlacementInput {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Ok(Option::<String>::deserialize(deserializer)?.map_or(Self::Unset, Self::Set))
    }
}

/// Refuses an argv whose program (first element) contains whitespace, such as
/// `["npm run migrate"]`: Docker would look for a program literally named
/// `npm run migrate`, so the deployment could only fail. A whole command line
/// typed as one element is the only realistic way to get there; a program path
/// with a space can still be run through `["sh", "-c", "…"]`. Checked on input
/// only, so services stored before the check keep loading.
fn check_program(field: &'static str, argv: Option<&[String]>) -> Result<(), ValidationError> {
    match argv.and_then(<[String]>::first) {
        Some(program) if program.chars().any(char::is_whitespace) => {
            let split: Vec<&str> = program.split_whitespace().collect();
            Err(ValidationError::new(
                field,
                program.as_str(),
                format!(
                    "the program contains whitespace; {field} is an argument vector, one argument per element (for example {split:?})"
                ),
            ))
        }
        _ => Ok(()),
    }
}

fn non_zero_port(port: u16, what: &'static str) -> Result<NonZeroU16, ValidationError> {
    NonZeroU16::new(port).ok_or_else(|| ValidationError::new(what, "0", "must be 1-65535"))
}

fn threshold(value: Option<u32>) -> Result<NonZeroU32, ValidationError> {
    match value {
        None => Ok(ProbeSpec::DEFAULT_THRESHOLD),
        Some(v) => NonZeroU32::new(v)
            .ok_or_else(|| ValidationError::new("probe threshold", "0", "must be positive")),
    }
}

impl ProbeInput {
    fn to_spec(&self) -> Result<ProbeSpec, ValidationError> {
        let defaults = ProbeSpec::tcp();
        let kind = match (self.kind.as_str(), &self.path) {
            ("http", Some(path)) => ProbeKind::Http { path: path.clone() },
            ("http", None) => ProbeKind::Http { path: "/".into() },
            ("tcp", None) => ProbeKind::Tcp,
            ("tcp", Some(_)) => {
                return Err(ValidationError::new(
                    "probe",
                    "tcp",
                    "tcp probes take no path",
                ));
            }
            (other, _) => {
                return Err(ValidationError::new(
                    "probe kind",
                    other,
                    "expected http or tcp",
                ));
            }
        };
        let spec = ProbeSpec {
            kind,
            port: self
                .port
                .map(|p| non_zero_port(p, "probe port"))
                .transpose()?,
            interval: self
                .interval_ms
                .map_or(defaults.interval, Duration::from_millis),
            timeout: self
                .timeout_ms
                .map_or(defaults.timeout, Duration::from_millis),
            healthy_threshold: threshold(self.healthy_threshold)?,
            unhealthy_threshold: threshold(self.unhealthy_threshold)?,
        };
        spec.validate()?;
        Ok(spec)
    }
}

impl ServiceInput {
    /// Applies the input to `service` (everything except identity, desired state
    /// and shedding) and returns the requested domains. A `null` environment
    /// value takes the variable's value from `service` as it was.
    fn apply(&self, service: &mut Service) -> Result<BTreeSet<RouteMatch>, ValidationError> {
        if !self.image.trim().is_empty() {
            service.image = ImageRef::new(self.image.as_str())?;
        }
        service.tier = self
            .tier
            .as_deref()
            .map_or(Ok(Tier::default()), str::parse)?;
        service.exposure = match self.port {
            Some(port) => Exposure::Public {
                port: non_zero_port(port, "port")?,
            },
            None => Exposure::Internal,
        };
        service.env = self
            .env
            .iter()
            .map(|(k, v)| {
                let key = EnvKey::new(k.as_str())?;
                let value = match v {
                    Some(value) => value.clone(),
                    None => service
                        .env
                        .iter()
                        .find(|(current, _)| **current == key)
                        .map(|(_, value)| value.to_owned())
                        .ok_or_else(|| {
                            ValidationError::new(
                                "env",
                                k.as_str(),
                                "is null but has no current value to keep",
                            )
                        })?,
                };
                Ok((key, value))
            })
            .collect::<Result<_, ValidationError>>()?;
        service.secrets = self
            .secrets
            .iter()
            .map(|k| {
                Ok(SecretRef {
                    key: EnvKey::new(k.as_str())?,
                })
            })
            .collect::<Result<_, ValidationError>>()?;
        service.probe = self.probe.as_ref().map(ProbeInput::to_spec).transpose()?;
        service.stop_grace = self
            .stop_grace_secs
            .map_or(Service::DEFAULT_STOP_GRACE, Duration::from_secs);
        check_program("migrate_cmd", self.migrate_cmd.as_deref())?;
        check_program("command", self.command.as_deref())?;
        service.migrate_cmd.clone_from(&self.migrate_cmd);
        match self.command.as_deref() {
            None => {}
            Some([]) => service.command = None,
            Some(argv) => service.command = Some(argv.to_vec()),
        }
        if let Some(volumes) = &self.volumes {
            service.volumes = volumes
                .iter()
                .map(VolumeInput::to_volume)
                .collect::<Result<_, _>>()?;
        }
        if let Some(strategy) = &self.deploy_strategy {
            service.deploy_strategy = strategy.parse::<DeployStrategy>()?;
        }
        match &self.placement {
            PlacementInput::Keep => {}
            PlacementInput::Unset => service.placement = None,
            PlacementInput::Set(placement) => {
                service.placement = Some(placement.parse::<Placement>()?);
            }
        }
        service.validate()?;
        // A set: two spellings of a domain are one.
        let domains = self
            .domains
            .iter()
            .map(|d| d.parse())
            .collect::<Result<BTreeSet<RouteMatch>, _>>()?;
        if !domains.is_empty() && !service.exposure.is_public() {
            return Err(ValidationError::new(
                "service",
                service.name.as_str(),
                "internal services cannot have domains",
            ));
        }
        Ok(domains)
    }
}

impl ControlPlane {
    /// Creates a project.
    ///
    /// # Errors
    ///
    /// `Invalid` for a bad name, `Conflict` if it exists.
    pub async fn create_project(&self, input: ProjectInput) -> Result<Project, AppError> {
        let mut project = Project::new(
            ProjectId::generate(),
            ProjectName::new(input.name)?,
            self.clock.now(),
        );
        project.display_name = input.display_name.map(DisplayName::new).transpose()?;
        project.internal_network = input.internal_network;
        self.repos.projects.insert(&project).await?;
        info!(project = %project.name, "project created");
        Ok(project)
    }

    /// Lists projects.
    ///
    /// # Errors
    ///
    /// Persistence failures.
    pub async fn projects(&self) -> Result<Vec<Project>, AppError> {
        Ok(self.repos.projects.list().await?)
    }

    /// Loads a project.
    ///
    /// # Errors
    ///
    /// `NotFound` if it does not exist.
    pub async fn project(&self, name: &str) -> Result<Project, AppError> {
        self.find_project(name).await
    }

    /// Changes a project's display name. The name (slug) never changes: it is
    /// part of container, network and webhook names.
    ///
    /// # Errors
    ///
    /// `NotFound`, or `Invalid` for a bad display name.
    pub async fn update_project(
        &self,
        name: &str,
        input: ProjectUpdate,
    ) -> Result<Project, AppError> {
        let mut project = self.find_project(name).await?;
        match input.display_name {
            DisplayNameInput::Keep => return Ok(project),
            DisplayNameInput::Unset => project.display_name = None,
            DisplayNameInput::Set(value) => project.display_name = Some(DisplayName::new(value)?),
        }
        self.repos.projects.update(&project).await?;
        info!(project = %project.name, display_name = project.label(), "project updated");
        Ok(project)
    }

    /// Deletes a project after removing every one of its services from the node.
    ///
    /// # Errors
    ///
    /// `NotFound`, or agent/persistence failures.
    pub async fn delete_project(&self, name: &str) -> Result<(), AppError> {
        let project = self.find_project(name).await?;
        let mut nodes = BTreeSet::new();
        for service in self.repos.services.list_by_project(project.id).await? {
            nodes.extend(self.remove_from_nodes(&project, service).await?);
        }
        self.repos.projects.delete(project.id).await?;
        info!(project = %project.name, "project deleted");
        self.push_desired(nodes).await;
        Ok(())
    }

    /// Creates a service. It runs nothing until its first deployment; its domains
    /// answer `503` until then. The remote nodes it is placed on cache it in
    /// their desired state at once.
    ///
    /// # Errors
    ///
    /// `Invalid` input, `Conflict` for a duplicate name or the reasons of
    /// [`Self::check_domains`].
    pub async fn create_service(
        &self,
        project: &str,
        input: ServiceInput,
    ) -> Result<(Service, Vec<ServiceDomain>), AppError> {
        let project = self.find_project(project).await?;
        let name = input
            .name
            .as_deref()
            .ok_or_else(|| ValidationError::new("service", "", "a name is required"))?;
        let name = ServiceName::new(name)?;
        let source = input.source.change()?;
        let image = match (input.image.trim(), &source) {
            ("", SourceChange::Github(_)) => build_repository(&project.name, &name)?,
            (image, _) => ImageRef::new(image)?,
        };
        let mut service = Service::new(
            ServiceId::generate(),
            project.id,
            name,
            image,
            self.clock.now(),
        );
        let wanted = input.apply(&mut service)?;
        self.check_domains(&service, &wanted, &self.node_views().await?)
            .await?;
        self.check_source(&service, &source).await?;
        self.repos.services.insert(&service).await?;
        if let Err(err) = self.store_source(service.id, &source).await {
            self.repos.services.delete(service.id).await?;
            return Err(err);
        }
        let domains = match self.replace_domains(&service, wanted).await {
            Ok(domains) => domains,
            Err(err) => {
                // Lost a race for a domain: do not leave a half-created service.
                self.repos.services.delete(service.id).await?;
                return Err(err);
            }
        };
        let nodes = self.sync_route(&project, &service).await;
        self.push_desired(nodes).await;
        info!(service = %service.name, project = %project.name, "service created");
        Ok((service, domains))
    }

    /// Lists the services of a project, `shed` as reported by the agent.
    ///
    /// # Errors
    ///
    /// `NotFound` project, persistence failures.
    pub async fn services(&self, project: &str) -> Result<Vec<Service>, AppError> {
        let project = self.find_project(project).await?;
        let mut services = self.repos.services.list_by_project(project.id).await?;
        self.mark_shed(&mut services).await;
        Ok(services)
    }

    /// Loads a service and its domains.
    ///
    /// # Errors
    ///
    /// `NotFound`.
    pub async fn service(
        &self,
        project: &str,
        name: &str,
    ) -> Result<(Service, Vec<ServiceDomain>), AppError> {
        let (_, mut service) = self.find_service(project, name).await?;
        let domains = self.repos.domains.list_by_service(service.id).await?;
        self.mark_shed(std::slice::from_mut(&mut service)).await;
        Ok((service, domains))
    }

    /// Replaces a service's configuration. Takes effect for containers at the next
    /// deployment; domain changes are routed immediately (a shed service keeps
    /// its maintenance route), and a tier change applies to the next shedding
    /// decision.
    ///
    /// The desired state of every remote node that runs the service, before or
    /// after the change, is pushed. When the placement changes, nodes that no
    /// longer run the service have it removed (best effort); nodes that gain it
    /// run it after its next deployment.
    ///
    /// # Errors
    ///
    /// `NotFound`, `Invalid` input, `Conflict` for the reasons of
    /// [`Self::check_domains`].
    pub async fn update_service(
        &self,
        project: &str,
        name: &str,
        input: ServiceInput,
    ) -> Result<(Service, Vec<ServiceDomain>), AppError> {
        let (project, mut service) = self.find_service(project, name).await?;
        if input
            .name
            .as_deref()
            .is_some_and(|n| n != service.name.as_str())
        {
            return Err(ValidationError::new(
                "service",
                service.name.as_str(),
                "renaming a service is not supported",
            )
            .into());
        }
        let views = self.node_views().await?;
        let before = placed_or_none(&service, &views);
        let wanted = input.apply(&mut service)?;
        self.check_domains(&service, &wanted, &views).await?;
        let source = input.source.change()?;
        if source == SourceChange::Keep && self.service_source(service.id).await?.is_some() {
            // A kept GitHub source must still fit the new placement (its
            // installation is checked when it builds, so a service whose
            // App was uninstalled can still be edited).
            self.build_node(&service).await?;
        }
        self.check_source(&service, &source).await?;
        service.updated_at = self.clock.now();
        self.repos.services.update(&service).await?;
        self.store_source(service.id, &source).await?;
        let domains = self.replace_domains(&service, wanted).await?;
        let after = self.sync_route(&project, &service).await;
        let lost: BTreeSet<NodeId> = before.difference(&after).copied().collect();
        for node in self.reachable(&lost) {
            self.remove_from(&node, &project, service.clone()).await;
        }
        self.push_desired(before.union(&after).copied()).await;
        self.mark_shed(std::slice::from_mut(&mut service)).await;
        Ok((service, domains))
    }

    /// Removes a service from the nodes it runs on and deletes it.
    ///
    /// # Errors
    ///
    /// `NotFound`, agent or persistence failures.
    pub async fn delete_service(&self, project: &str, name: &str) -> Result<(), AppError> {
        let (project, service) = self.find_service(project, name).await?;
        let id = service.id;
        let nodes = self.remove_from_nodes(&project, service).await?;
        self.repos.services.delete(id).await?;
        self.push_desired(nodes).await;
        Ok(())
    }

    /// Starts a deployed service on every node it is placed on, or on `node`
    /// only.
    ///
    /// # Errors
    ///
    /// The errors of [`Self::stop_service`].
    pub async fn start_service(
        &self,
        project: &str,
        name: &str,
        node: Option<&str>,
    ) -> Result<(), AppError> {
        let (def, nodes) = self
            .set_desired_state(project, name, node, DesiredState::Running)
            .await?;
        let mut first_error = None;
        for node in nodes {
            if let Err(err) = node.agent.start(def.clone()).await {
                warn!(service = %def.service.name, node = %node.name, error = %err, "start failed on a node");
                first_error.get_or_insert(err);
            }
        }
        first_error.map_or(Ok(()), |err| Err(err.into()))
    }

    /// Stops a deployed service (its domains answer `503`) on every node it
    /// is placed on, or on `node` only. Every node is tried; the first
    /// failure is returned.
    ///
    /// The running/stopped intent is one per service: with `node`, the
    /// command is refused unless the intent already is the requested one or
    /// the service runs on that node alone.
    ///
    /// # Errors
    ///
    /// `NotFound` service, placement errors and `Conflict` when the service
    /// is never deployed, is not placed on `node` or would need an intent of
    /// its own on `node`; `Unavailable` without an agent or when a node is
    /// offline; the errors of choosing `node` (`404`, `409` revoked).
    pub async fn stop_service(
        &self,
        project: &str,
        name: &str,
        node: Option<&str>,
    ) -> Result<(), AppError> {
        let (def, nodes) = self
            .set_desired_state(project, name, node, DesiredState::Stopped)
            .await?;
        let mut first_error = None;
        for node in nodes {
            if let Err(err) = node.agent.stop(def.clone()).await {
                warn!(service = %def.service.name, node = %node.name, error = %err, "stop failed on a node");
                first_error.get_or_insert(err);
            }
        }
        first_error.map_or(Ok(()), |err| Err(err.into()))
    }

    /// Restarts a deployed service on every node it is placed on, or on
    /// `node` only.
    ///
    /// # Errors
    ///
    /// The errors of [`Self::stop_service`].
    pub async fn restart_service(
        &self,
        project: &str,
        name: &str,
        node: Option<&str>,
    ) -> Result<(), AppError> {
        let (def, nodes) = self
            .set_desired_state(project, name, node, DesiredState::Running)
            .await?;
        let mut first_error = None;
        for node in nodes {
            if let Err(err) = node.agent.restart(def.clone()).await {
                warn!(service = %def.service.name, node = %node.name, error = %err, "restart failed on a node");
                first_error.get_or_insert(err);
            }
        }
        first_error.map_or(Ok(()), |err| Err(err.into()))
    }

    /// Records `state` as the service's intent and returns its definition and
    /// the nodes to send it to: every node it is placed on, or `node` only
    /// (resolved first: nothing changes when they cannot be reached).
    ///
    /// The intent is shared by every node of the service, so changing it for
    /// one node of several is refused (`409`): the others would follow it at
    /// their next desired-state snapshot.
    async fn set_desired_state(
        &self,
        project: &str,
        name: &str,
        node: Option<&str>,
        state: DesiredState,
    ) -> Result<(ServiceDefinition, Vec<DirectoryEntry>), AppError> {
        let (project, mut service) = self.find_service(project, name).await?;
        let (nodes, placed) = self.select_nodes(&service, node).await?;
        if service.desired_state != state {
            if let (Some(node), true) = (node, placed > 1) {
                return Err(AppError::Conflict(format!(
                    "service `{}` is {} on its {placed} nodes and that state is shared: {} it on \
                     every node (without a node) rather than on `{node}` alone",
                    service.name,
                    intent(service.desired_state),
                    verb(state),
                )));
            }
            service.desired_state = state;
            service.updated_at = self.clock.now();
            self.repos.services.update(&service).await?;
        }
        Ok((self.definition(project, service).await?, nodes))
    }

    /// The services (`project/service`) with a domain on the published
    /// dashboard's host (`[dashboard] publish`), whatever its path: checked at
    /// start, because the dashboard route and a service route cannot share a
    /// host.
    ///
    /// # Errors
    ///
    /// `Internal` storage failure.
    pub async fn services_on_dashboard_host(&self) -> Result<Vec<String>, AppError> {
        let Some(host) = &self.options.dashboard_host else {
            return Ok(Vec::new());
        };
        let mut services = BTreeSet::new();
        for domain in self.repos.domains.list_by_hostname(host).await? {
            if let Some(service) = self.repos.services.get(domain.service_id).await? {
                services.insert(self.full_name(&service).await?);
            }
        }
        Ok(services.into_iter().collect())
    }

    /// `project/service`.
    async fn full_name(&self, service: &Service) -> Result<String, AppError> {
        let project = self.repos.projects.get(service.project_id).await?;
        let project = project.map_or_else(|| "?".to_owned(), |p| p.name.to_string());
        Ok(format!("{project}/{}", service.name))
    }

    /// Whether `service` can have the domains `wanted`. `Conflict` when:
    ///
    /// - one is on the dashboard's host, whatever its path;
    /// - one belongs to another service;
    /// - another service on the same host has a different placement: each node
    ///   routes only its own services, so the paths of the host would answer
    ///   differently on each node;
    /// - one has a path and a node of the service runs an agent too old for it.
    pub(super) async fn check_domains(
        &self,
        service: &Service,
        wanted: &BTreeSet<RouteMatch>,
        views: &[NodeView],
    ) -> Result<(), AppError> {
        if let Some(host) = &self.options.dashboard_host
            && wanted.iter().any(|domain| domain.host == *host)
        {
            return Err(AppError::Conflict(format!(
                "hostname `{host}` serves the Zefir dashboard (auth.public_url)"
            )));
        }
        let placement = effective_placement(service.placement.as_ref(), views);
        let hosts: BTreeSet<&Hostname> = wanted.iter().map(|domain| &domain.host).collect();
        for host in hosts {
            for taken in self.repos.domains.list_by_hostname(host).await? {
                if taken.service_id == service.id {
                    continue;
                }
                let Some(owner) = self.repos.services.get(taken.service_id).await? else {
                    continue;
                };
                if wanted.contains(&taken.route_match()) {
                    return Err(AppError::Conflict(format!(
                        "domain `{}` is already routed to service `{}`",
                        taken.route_match(),
                        self.full_name(&owner).await?
                    )));
                }
                if effective_placement(owner.placement.as_ref(), views) != placement {
                    return Err(AppError::Conflict(format!(
                        "service `{}` also has a domain on `{host}`: services that share a \
                         hostname need the same placement",
                        self.full_name(&owner).await?
                    )));
                }
            }
        }
        if wanted.iter().any(|domain| domain.path.is_some()) {
            check_path_routing(&self.reachable(&placed_or_none(service, views)))?;
        }
        Ok(())
    }

    async fn replace_domains(
        &self,
        service: &Service,
        mut wanted: BTreeSet<RouteMatch>,
    ) -> Result<Vec<ServiceDomain>, AppError> {
        for domain in self.repos.domains.list_by_service(service.id).await? {
            if !wanted.remove(&domain.route_match()) {
                self.repos.domains.delete(domain.id).await?;
            }
        }
        for RouteMatch { host, path } in wanted {
            self.repos
                .domains
                .insert(&ServiceDomain {
                    id: DomainId::generate(),
                    service_id: service.id,
                    hostname: host,
                    path,
                    created_at: self.clock.now(),
                })
                .await?;
        }
        Ok(self.repos.domains.list_by_service(service.id).await?)
    }

    /// Syncs the service's route on every reachable node it is placed on and
    /// returns those nodes (by id, reachable or not). Best effort: a route
    /// that fails to sync is fixed by the next deployment.
    async fn sync_route(&self, project: &Project, service: &Service) -> BTreeSet<NodeId> {
        let nodes = match self.node_views().await {
            Ok(views) => placed_or_none(service, &views),
            Err(err) => {
                warn!(service = %service.name, error = %err, "could not sync the route");
                return BTreeSet::new();
            }
        };
        let reachable = self.reachable(&nodes);
        if reachable.is_empty() {
            return nodes;
        }
        let def = match self.definition(project.clone(), service.clone()).await {
            Ok(def) => def,
            Err(err) => {
                warn!(service = %service.name, error = %err, "could not sync the route");
                return nodes;
            }
        };
        for node in reachable {
            if let Err(err) = node.agent.sync_route(def.clone()).await {
                warn!(service = %service.name, node = %node.name, error = %err, "could not sync the route");
            }
        }
        nodes
    }

    /// Removes the service from every reachable node it is placed on (a
    /// placement that selects no node removes nothing) and returns those
    /// nodes.
    async fn remove_from_nodes(
        &self,
        project: &Project,
        service: Service,
    ) -> Result<BTreeSet<NodeId>, AppError> {
        let nodes = placed_or_none(&service, &self.node_views().await?);
        let reachable = self.reachable(&nodes);
        if !reachable.is_empty() {
            let def = self.definition(project.clone(), service).await?;
            for node in reachable {
                node.agent.remove(def.clone()).await?;
            }
        }
        Ok(nodes)
    }
}

/// How a service's intent reads in a message.
const fn intent(state: DesiredState) -> &'static str {
    match state {
        DesiredState::Running => "running",
        DesiredState::Stopped => "stopped",
    }
}

/// The operation that sets `state`.
const fn verb(state: DesiredState) -> &'static str {
    match state {
        DesiredState::Running => "start",
        DesiredState::Stopped => "stop",
    }
}
