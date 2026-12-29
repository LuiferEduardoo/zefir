//! Importing a Docker Compose file: a preview that stores nothing, then the
//! creation of exactly what was previewed (plan 0013, `docs/compose.md`).
//!
//! The planning itself is [`zefir_domain::compose`]; the YAML is read by
//! [`crate::compose`].

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::num::NonZeroU16;
use std::sync::{Arc, OnceLock};

use hmac::{Hmac, KeyInit as _, Mac as _};
use serde::Deserialize;
use sha2::Sha256;
use subtle::ConstantTimeEq as _;
use tracing::info;
use zefir_domain::compose::{
    Choices, ComposePlan, Finding, Import, PlannedService, PlannedVariable, ServiceChoices, plan,
};
use zefir_domain::{
    DisplayName, Exposure, NodeName, Placement, Project, ProjectId, ProjectName, SecretValue,
    Service, ServiceId, ServiceName,
};
use zeroize::Zeroizing;

use super::stack::{CreatedServices, Stack, StackService};
use super::{
    AppError, ControlPlane, PlacementInput, ProbeInput, ProjectInput, ServiceInput, SourceInput,
    VolumeInput,
};
use crate::compose::{MAX_ENV_FILE_BYTES, MAX_ENV_FILES, MAX_FILE_BYTES, read_yaml};

/// Text that may hold credentials: wiped on drop, never printed.
#[derive(Clone, Default, Deserialize)]
#[serde(from = "String")]
pub struct Sensitive(Zeroizing<String>);

impl From<String> for Sensitive {
    fn from(text: String) -> Self {
        Self(Zeroizing::new(text))
    }
}

impl fmt::Debug for Sensitive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<redacted>")
    }
}

/// Body of `POST /compose/preview` and `POST /compose/import`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComposeInput {
    /// Name (slug) of the project to create.
    pub project: String,
    /// Display name of the project.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Node every service is placed on; absent for the default node.
    #[serde(default)]
    pub node: Option<String>,
    /// The Compose file.
    pub file: Sensitive,
    /// The `.env` next to it, for `${…}`.
    #[serde(default)]
    pub env: Sensitive,
    /// The contents of the files its `env_file` keys name, by path.
    #[serde(default)]
    pub env_files: BTreeMap<String, Sensitive>,
    /// The profiles to import.
    #[serde(default)]
    pub profiles: BTreeSet<String>,
    /// Decisions about each service.
    #[serde(default)]
    pub services: BTreeMap<String, ComposeServiceInput>,
    /// Relative paths replaced by a volume that starts empty.
    #[serde(default)]
    pub empty_volumes: BTreeSet<String>,
    /// Paths of the server the services may use.
    #[serde(default)]
    pub host_paths: BTreeSet<String>,
    /// What the preview answered; required to import.
    #[serde(default)]
    pub digest: Option<String>,
}

/// Decisions about a service of a Compose file.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComposeServiceInput {
    /// Its domains (`host` or `host/path`); with one it becomes public.
    #[serde(default)]
    pub domains: Vec<String>,
    /// The port it listens on.
    #[serde(default)]
    pub port: Option<u16>,
    /// The port that is probed; 0 for none.
    #[serde(default)]
    pub probe_port: Option<u16>,
    /// By variable, whether it is stored as a sealed secret.
    #[serde(default)]
    pub secrets: BTreeMap<String, bool>,
}

/// The answer of a preview.
#[derive(Debug)]
pub struct ComposePreview {
    /// The project to create.
    pub project: ProjectName,
    /// What would be created.
    pub plan: ComposePlan,
    /// What is in the way outside of the file: a name, a node or a domain.
    pub conflicts: Vec<String>,
    /// Names this plan for the import; `None` if it cannot be imported.
    pub digest: Option<String>,
}

/// The outcome of an import.
#[derive(Debug)]
pub enum ComposeImport {
    /// The project exists and its services are being deployed.
    Created {
        /// The project.
        project: Project,
        /// Its services with their domains, in the order of the file.
        services: CreatedServices,
        /// Service names by level: the order the deployments run in.
        deploy_order: Vec<Vec<String>>,
    },
    /// The file has blockers: nothing was created.
    Blocked(Box<ComposePlan>),
}

/// A checked request with its plan.
struct Prepared {
    project: ProjectName,
    display_name: Option<DisplayName>,
    node: Option<NodeName>,
    plan: ComposePlan,
}

impl ControlPlane {
    /// Plans the import of a Compose file. Nothing is stored.
    ///
    /// # Errors
    ///
    /// `Invalid` or `BadRequest` if the request itself is malformed or over a
    /// limit. A file with problems is not an error: its plan has them.
    pub async fn preview_compose(&self, input: ComposeInput) -> Result<ComposePreview, AppError> {
        let prepared = prepare(input).await?;
        let conflicts = self.compose_conflicts(&prepared).await?;
        let digest = if prepared.plan.is_blocked() || !conflicts.is_empty() {
            None
        } else {
            Some(hex::encode(digest(&prepared)?))
        };
        Ok(ComposePreview {
            project: prepared.project,
            plan: prepared.plan,
            conflicts,
            digest,
        })
    }

    /// Creates the project of a Compose file that was previewed, and deploys its
    /// services in order in the background, like
    /// [`Self::instantiate_template`]. Nothing is left behind if a service
    /// cannot be created.
    ///
    /// # Errors
    ///
    /// As [`Self::preview_compose`]; `Conflict` if the plan is not the one the
    /// digest names, or if the project, the node or a domain is in the way.
    pub async fn import_compose(
        self: &Arc<Self>,
        input: ComposeInput,
    ) -> Result<ComposeImport, AppError> {
        let claimed = input.digest.clone().unwrap_or_default();
        let prepared = prepare(input).await?;
        if prepared.plan.is_blocked() {
            return Ok(ComposeImport::Blocked(Box::new(prepared.plan)));
        }
        let actual = hex::encode(digest(&prepared)?);
        if !bool::from(actual.as_bytes().ct_eq(claimed.as_bytes())) {
            return Err(AppError::Conflict(
                "this is not what was previewed: preview it again".to_owned(),
            ));
        }
        let conflicts = self.compose_conflicts(&prepared).await?;
        if !conflicts.is_empty() {
            return Err(AppError::Conflict(conflicts.join("; ")));
        }
        let deploy_order = prepared.plan.levels.clone();
        let (project, services) = self
            .create_stack(stack(prepared))
            .await
            .map_err(without_value)?;
        info!(project = %project.name, services = services.len(), "compose file imported");
        self.spawn_stack_deployment(&project, deploy_order.clone());
        Ok(ComposeImport::Created {
            project,
            services,
            deploy_order,
        })
    }

    /// What keeps a plan from being created now, whatever the file says.
    async fn compose_conflicts(&self, prepared: &Prepared) -> Result<Vec<String>, AppError> {
        let mut conflicts = Vec::new();
        match self.find_project(prepared.project.as_str()).await {
            Ok(project) => conflicts.push(format!("project `{}` already exists", project.name)),
            Err(AppError::NotFound(_)) => {}
            Err(err) => return Err(err),
        }
        let views = self.node_views().await?;
        if let Some(node) = &prepared.node
            && !views.iter().any(|view| view.name == *node)
        {
            conflicts.push(format!("node `{node}` does not exist"));
            return Ok(conflicts);
        }
        for planned in &prepared.plan.services {
            let (Some(image), Ok(name)) = (&planned.image, ServiceName::new(&*planned.name)) else {
                continue;
            };
            let mut service = Service::new(
                ServiceId::generate(),
                ProjectId::generate(),
                name,
                image.clone(),
                self.clock.now(),
            );
            if let Some(port) = planned.port.and_then(NonZeroU16::new) {
                service.exposure = Exposure::Public { port };
            }
            service.placement = prepared.node.clone().map(Placement::Node);
            match self.check_domains(&service, &planned.domains, &views).await {
                Ok(()) => {}
                Err(AppError::Conflict(message)) => conflicts.push(message),
                Err(err) => return Err(err),
            }
        }
        Ok(conflicts)
    }
}

/// Checks the request and plans it. Reading and planning take time that depends
/// on the file, so they run outside of the async threads.
async fn prepare(input: ComposeInput) -> Result<Prepared, AppError> {
    let project = ProjectName::new(input.project)?;
    let display_name = input
        .display_name
        .filter(|name| !name.trim().is_empty())
        .map(DisplayName::new)
        .transpose()?;
    let node = input.node.map(NodeName::new).transpose()?;
    let too_big = |what: &str, max: usize| {
        AppError::BadRequest(format!("{what} is larger than {} KiB", max / 1024))
    };
    if input.file.0.len() > MAX_FILE_BYTES {
        return Err(too_big("the Compose file", MAX_FILE_BYTES));
    }
    if input.env_files.len() > MAX_ENV_FILES {
        return Err(AppError::BadRequest(format!(
            "at most {MAX_ENV_FILES} env files can be given"
        )));
    }
    let env_files = input.env_files.values().chain([&input.env]);
    if env_files
        .into_iter()
        .any(|text| text.0.len() > MAX_ENV_FILE_BYTES)
    {
        return Err(too_big("an env file", MAX_ENV_FILE_BYTES));
    }
    let choices = Choices {
        profiles: input.profiles,
        services: input
            .services
            .into_iter()
            .map(|(name, service)| (name, service.into()))
            .collect(),
        empty_volumes: input.empty_volumes,
        host_paths: input.host_paths,
    };
    let env_files: BTreeMap<String, Zeroizing<String>> = input
        .env_files
        .into_iter()
        .map(|(path, text)| (path, text.0))
        .collect();
    let (file, env, name) = (input.file.0, input.env.0, project.clone());
    let plan = tokio::task::spawn_blocking(move || match read_yaml(&file) {
        Ok(file) => plan(&Import {
            project: &name,
            file: &file,
            dotenv: &env,
            env_files: &env_files,
            choices: &choices,
        }),
        Err(error) => ComposePlan {
            findings: vec![Finding::from(error)],
            ..ComposePlan::default()
        },
    })
    .await
    .map_err(|_| AppError::Internal("planning a compose file panicked".to_owned()))?;
    Ok(Prepared {
        project,
        display_name,
        node,
        plan,
    })
}

impl From<ComposeServiceInput> for ServiceChoices {
    fn from(input: ComposeServiceInput) -> Self {
        Self {
            domains: input.domains,
            port: input.port,
            probe_port: input.probe_port,
            secrets: input.secrets,
        }
    }
}

/// The project and services of a plan without blockers.
fn stack(prepared: Prepared) -> Stack {
    let placement = |node: &Option<NodeName>| match node {
        Some(node) => PlacementInput::Set(format!("node:{node}")),
        None => PlacementInput::Keep,
    };
    Stack {
        project: ProjectInput {
            name: prepared.project.to_string(),
            display_name: prepared.display_name.map(|name| name.to_string()),
            internal_network: prepared.plan.internal_network,
        },
        services: prepared
            .plan
            .services
            .into_iter()
            .map(|service| stack_service(service, placement(&prepared.node)))
            .collect(),
    }
}

fn stack_service(planned: PlannedService, placement: PlacementInput) -> StackService {
    let public = !planned.domains.is_empty();
    let mut env = BTreeMap::new();
    let mut secrets = Vec::new();
    for (name, variable) in planned.variables {
        if variable.secret {
            let value = SecretValue::new(variable.value.as_bytes());
            secrets.push((name, value));
        } else {
            env.insert(name, Some(variable.value.to_string()));
        }
    }
    let input = ServiceInput {
        name: Some(planned.name),
        image: planned.image.map(|i| i.to_string()).unwrap_or_default(),
        tier: None,
        port: planned.port.filter(|_| public),
        env,
        secrets: secrets.iter().map(|(name, _)| name.clone()).collect(),
        probe: planned.probe_port.map(|port| ProbeInput {
            kind: "tcp".to_owned(),
            path: None,
            port: Some(port),
            interval_ms: None,
            timeout_ms: None,
            healthy_threshold: None,
            unhealthy_threshold: None,
        }),
        stop_grace_secs: planned.stop_grace_secs,
        migrate_cmd: None,
        command: planned.command,
        domains: planned.domains.iter().map(ToString::to_string).collect(),
        placement,
        volumes: Some(
            planned
                .volumes
                .iter()
                .map(|volume| VolumeInput {
                    source: volume.source.to_string(),
                    target: volume.target.to_string(),
                    read_only: volume.read_only,
                })
                .collect(),
        ),
        deploy_strategy: Some(planned.strategy.as_str().to_owned()),
        source: SourceInput::Keep,
    };
    StackService {
        input,
        secrets,
        connection: None,
    }
}

/// A [`zefir_domain::ValidationError`] prints the value it refuses, which here
/// comes from the file.
fn without_value(err: AppError) -> AppError {
    match err {
        AppError::Invalid(err) => {
            AppError::BadRequest(format!("a service of the file has an invalid {}", err.kind))
        }
        err => err,
    }
}

/// The key of the digests: random and only in memory, so that a digest cannot be
/// used to try out passwords and stops being valid when the server restarts.
fn digest_key() -> Result<&'static [u8; 32], AppError> {
    static KEY: OnceLock<[u8; 32]> = OnceLock::new();
    if let Some(key) = KEY.get() {
        return Ok(key);
    }
    let mut key = [0; 32];
    getrandom::fill(&mut key).map_err(|e| AppError::Internal(format!("no random source: {e}")))?;
    Ok(KEY.get_or_init(|| key))
}

/// Every part of a plan with its length before it, so that no two plans are
/// written the same way.
struct Canonical(Hmac<Sha256>);

impl Canonical {
    fn text(&mut self, text: &str) {
        self.0.update(&(text.len() as u64).to_be_bytes());
        self.0.update(text.as_bytes());
    }

    fn list<T: AsRef<str>>(&mut self, items: impl IntoIterator<Item = T>) {
        let items: Vec<T> = items.into_iter().collect();
        self.number(Some(items.len() as u64));
        for item in &items {
            self.text(item.as_ref());
        }
    }

    fn number(&mut self, number: Option<u64>) {
        self.text(&number.map_or_else(|| "-".to_owned(), |n| n.to_string()));
    }

    fn service(&mut self, service: &PlannedService) {
        // Without `..`: a new field has to be decided here.
        let PlannedService {
            name,
            line: _,
            image,
            command,
            command_sensitive: _,
            variables,
            volumes,
            ports: _,
            port,
            domains,
            suggested_domains: _,
            probe_port,
            stop_grace_secs,
            strategy,
            depends_on,
            inferred: _,
        } = service;
        self.text(name);
        self.text(image.as_ref().map_or("", |image| image.as_str()));
        self.number(command.as_ref().map(|c| c.len() as u64));
        self.list(command.iter().flatten());
        self.number(Some(variables.len() as u64));
        for (name, variable) in variables {
            let PlannedVariable {
                value,
                secret,
                detected: _,
            } = variable;
            self.text(name);
            self.text(value);
            self.number(Some(u64::from(*secret)));
        }
        self.number(Some(volumes.len() as u64));
        for volume in volumes {
            self.text(volume.source.as_str());
            self.text(volume.target.as_str());
            self.number(Some(u64::from(volume.read_only)));
        }
        self.number(port.map(u64::from));
        self.list(domains.iter().map(ToString::to_string));
        self.number(probe_port.map(u64::from));
        self.number(*stop_grace_secs);
        self.text(strategy.as_str());
        self.list(depends_on);
    }
}

/// Names a plan: what is created and what the user was told about it.
fn digest(prepared: &Prepared) -> Result<[u8; 32], AppError> {
    let Prepared {
        project,
        display_name,
        node,
        plan,
    } = prepared;
    let mac = Hmac::<Sha256>::new_from_slice(digest_key()?)
        .map_err(|e| AppError::Internal(e.to_string()))?;
    let mut out = Canonical(mac);
    out.text(project.as_str());
    out.text(display_name.as_ref().map_or("", |name| name.as_str()));
    out.text(node.as_ref().map_or("", |node| node.as_str()));
    out.number(Some(u64::from(plan.internal_network)));
    out.number(Some(plan.services.len() as u64));
    for service in &plan.services {
        out.service(service);
    }
    out.number(Some(plan.levels.len() as u64));
    for level in &plan.levels {
        out.list(level);
    }
    out.list(plan.findings.iter().map(|finding| {
        format!(
            "{}:{}:{}",
            finding.level.as_str(),
            finding.service.as_deref().unwrap_or_default(),
            finding.message()
        )
    }));
    Ok(out.0.finalize().into_bytes().into())
}
