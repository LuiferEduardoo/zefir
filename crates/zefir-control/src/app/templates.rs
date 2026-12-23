//! The service catalog: listing templates and instantiating them (see
//! [`crate::templates`] and `docs/catalog.md`).
//!
//! Instantiating a template creates a **new** project with every service of
//! the template, generates its secrets (stored sealed as service secrets, and
//! each database's full connection URL as a project secret), then deploys the
//! services in dependency order in the background. The generated values are
//! returned once, in the response of the instantiation, and never again.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tracing::{info, warn};
use zefir_domain::{
    DeployTrigger, Hostname, NodeName, Project, ProjectName, RolloutStatus, SecretValue, Service,
    ServiceConnection, ServiceDomain, ServiceName, ValidationError,
};
use zeroize::Zeroizing;

use super::{
    AppError, ControlPlane, PlacementInput, ProbeInput, ProjectInput, SecretTarget, ServiceInput,
    SourceInput, VolumeInput,
};
use crate::templates::{
    Catalog, Charset, Context, SecretSpec, ServiceTemplate, Template, check_input,
    embedded_catalog, render, url_secret_key,
};

/// How long the background deployment of one dependency level may take
/// before the remaining levels are given up.
const LEVEL_TIMEOUT: Duration = Duration::from_mins(30);
/// Interval between two checks of a level's rollouts.
const POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Body of `POST /templates/{id}/instantiate`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstantiateInput {
    /// Name (slug) of the project to create; it must not exist.
    pub project: String,
    /// Display name; defaults to the template's name.
    #[serde(default)]
    pub display_name: Option<String>,
    /// Hostname of the public service (required when the template has one,
    /// refused otherwise).
    #[serde(default)]
    pub domain: Option<String>,
    /// Node every service is placed on; absent for the default node.
    #[serde(default)]
    pub node: Option<String>,
    /// Values of the template's inputs, by key.
    #[serde(default)]
    pub inputs: BTreeMap<String, String>,
}

/// A secret generated for an instantiation.
pub struct GeneratedSecret {
    /// The name in the template (`db_password`).
    pub name: String,
    /// The value. Returned once, never logged.
    pub value: Zeroizing<String>,
    /// Where it is used: `<service>/<VARIABLE>` for every service secret
    /// holding it (alone or within a longer value).
    pub used_by: Vec<String>,
}

impl fmt::Debug for GeneratedSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GeneratedSecret")
            .field("name", &self.name)
            .field("value", &"<redacted>")
            .field("used_by", &self.used_by)
            .finish()
    }
}

/// The result of [`ControlPlane::instantiate_template`].
#[derive(Debug)]
pub struct Instantiation {
    /// The new project.
    pub project: Project,
    /// Its services and their domains, in template order.
    pub services: Vec<(Service, Vec<ServiceDomain>)>,
    /// The generated secrets (plaintext, shown once).
    pub secrets: Vec<GeneratedSecret>,
    /// Service names by dependency level: the order the deployments run in.
    pub deploy_order: Vec<Vec<String>>,
}

/// Checked instantiation input.
struct Plan<'a> {
    template: &'a Template,
    project: ProjectName,
    display_name: String,
    domain: Option<Hostname>,
    node: Option<NodeName>,
    inputs: BTreeMap<String, String>,
}

impl ControlPlane {
    /// The embedded catalog.
    fn service_catalog() -> Result<&'static Catalog, AppError> {
        embedded_catalog().map_err(AppError::Internal)
    }

    /// Every catalog template, sorted by name.
    ///
    /// # Errors
    ///
    /// `Internal` if the embedded catalog is invalid (the server does not
    /// start then).
    pub fn templates(&self) -> Result<&'static [Template], AppError> {
        Ok(Self::service_catalog()?.templates())
    }

    /// One catalog template.
    ///
    /// # Errors
    ///
    /// `NotFound` for an unknown id.
    pub fn template(&self, id: &str) -> Result<&'static Template, AppError> {
        Self::service_catalog()?
            .get(id)
            .ok_or_else(|| AppError::NotFound(format!("template `{id}`")))
    }

    /// Creates a new project from a template: its services, their sealed
    /// secrets (generated now) and connection details, then deploys the
    /// services in dependency order in the background (a level starts when
    /// every rollout of the previous one succeeded; a failure stops the
    /// chain and leaves the remaining services undeployed).
    ///
    /// Nothing is left behind on failure: if any service cannot be created,
    /// the project is deleted again.
    ///
    /// # Errors
    ///
    /// `NotFound` template, `Invalid` input (project name, domain, node,
    /// inputs), `Conflict` if the project (or the domain) exists, persistence
    /// failures.
    pub async fn instantiate_template(
        self: &Arc<Self>,
        id: &str,
        input: InstantiateInput,
    ) -> Result<Instantiation, AppError> {
        let template = self.template(id)?;
        let plan = Self::plan(template, input)?;
        if let Some(node) = &plan.node
            && !self.node_views().await?.iter().any(|v| v.name == *node)
        {
            return Err(AppError::NotFound(format!("node `{node}`")));
        }
        let secrets = generate_secrets(&template.secrets)?;
        let project = self
            .create_project(ProjectInput {
                name: plan.project.to_string(),
                display_name: Some(plan.display_name.clone()),
                internal_network: false,
            })
            .await?;
        let services = match self.create_template_services(&plan, &secrets).await {
            Ok(services) => services,
            Err(err) => {
                if let Err(cleanup) = self.delete_project(plan.project.as_str()).await {
                    warn!(project = %plan.project, error = %cleanup, "could not delete a half-created project");
                }
                return Err(err);
            }
        };
        let deploy_order: Vec<Vec<String>> = template
            .levels()
            .iter()
            .map(|level| level.iter().map(|s| s.name.clone()).collect())
            .collect();
        info!(template = %template.id, project = %project.name, "template instantiated");
        let app = Arc::clone(self);
        let order = deploy_order.clone();
        let name = project.name.to_string();
        self.spawn(async move { app.deploy_levels(&name, order).await });
        Ok(Instantiation {
            project,
            services,
            secrets: describe_secrets(template, secrets),
            deploy_order,
        })
    }

    /// Validates the input against the template.
    fn plan(template: &Template, input: InstantiateInput) -> Result<Plan<'_>, AppError> {
        let project = ProjectName::new(input.project)?;
        let domain = match (template.public_service(), input.domain) {
            (Some(_), Some(domain)) if !domain.trim().is_empty() => Some(Hostname::new(domain)?),
            (Some(_), _) => {
                return Err(ValidationError::new(
                    "domain",
                    "",
                    "is required: the template has a public service",
                )
                .into());
            }
            (None, Some(domain)) if !domain.trim().is_empty() => {
                return Err(ValidationError::new(
                    "domain",
                    domain,
                    "is not used: the template has no public service",
                )
                .into());
            }
            (None, _) => None,
        };
        let node = input.node.map(NodeName::new).transpose()?;
        let mut inputs = BTreeMap::new();
        for (key, value) in &input.inputs {
            if template.input(key).is_none() {
                return Err(AppError::BadRequest(format!(
                    "the template has no input `{key}`"
                )));
            }
            if value.trim().is_empty() {
                continue;
            }
            inputs.insert(key.clone(), value.trim().to_owned());
        }
        for spec in &template.inputs {
            let value = match (inputs.get(&spec.key), &spec.default) {
                (Some(value), _) => value.clone(),
                (None, Some(default)) => default.clone(),
                (None, None) => {
                    return Err(AppError::BadRequest(format!(
                        "input `{}` is required",
                        spec.key
                    )));
                }
            };
            check_input(spec, &value).map_err(AppError::BadRequest)?;
            inputs.insert(spec.key.clone(), value);
        }
        let display_name = input
            .display_name
            .filter(|d| !d.trim().is_empty())
            .unwrap_or_else(|| template.name.clone());
        Ok(Plan {
            template,
            project,
            display_name,
            domain,
            node,
            inputs,
        })
    }

    /// Creates every service of the template, with its secrets and
    /// connection details.
    async fn create_template_services(
        &self,
        plan: &Plan<'_>,
        secrets: &BTreeMap<String, String>,
    ) -> Result<Vec<(Service, Vec<ServiceDomain>)>, AppError> {
        let project = plan.project.as_str();
        let domain = plan.domain.as_ref().map(ToString::to_string);
        let render_err = |e: String| AppError::Internal(format!("template rendering: {e}"));
        let plain_ctx = Context {
            domain: domain.as_deref(),
            project,
            inputs: &plan.inputs,
            secrets: &BTreeMap::new(),
        };
        let sealed = Context {
            secrets,
            ..plain_ctx
        };
        let mut created = Vec::new();
        for spec in &plan.template.services {
            let input = service_input(plan, spec, &plain_ctx).map_err(render_err)?;
            let (mut service, domains) = self.create_service(project, input).await?;
            for (key, value) in &spec.secret_env {
                let value = render(value, &sealed).map_err(render_err)?;
                self.set_secret(
                    SecretTarget::Service(project, spec.name.as_str()),
                    key,
                    SecretValue::new(value.into_bytes()),
                )
                .await?;
            }
            if let Some(template) = &spec.connection {
                let connection = connection(spec, template)?;
                let password = template.password.as_ref().and_then(|p| secrets.get(p));
                let url = connection.url(&service.name, password.map(String::as_str));
                if let Some(key) = &connection.url_secret {
                    self.set_secret(
                        SecretTarget::Project(project),
                        key.as_str(),
                        SecretValue::new(url.into_bytes()),
                    )
                    .await?;
                }
                service.connection = Some(connection);
                self.repos.services.update(&service).await?;
            }
            created.push((service, domains));
        }
        Ok(created)
    }

    /// Deploys `levels` of services of `project` one level after the other.
    async fn deploy_levels(&self, project: &str, levels: Vec<Vec<String>>) {
        for level in levels {
            let mut rollouts = Vec::new();
            for service in &level {
                let image = match self.service(project, service).await {
                    Ok((service, _)) => service.image.to_string(),
                    Err(err) => {
                        warn!(project, service, error = %err, "catalog deployment stopped: service is gone");
                        return;
                    }
                };
                match self
                    .deploy(project, service, &image, DeployTrigger::Manual)
                    .await
                {
                    Ok(rollout) => rollouts.push((service.clone(), rollout.id)),
                    Err(err) => {
                        warn!(project, service, error = %err, "catalog deployment stopped: the deploy was refused");
                        return;
                    }
                }
            }
            for (service, rollout) in rollouts {
                match self.wait_rollout(rollout).await {
                    Some(RolloutStatus::Succeeded) => {}
                    Some(status) => {
                        warn!(project, service, %status, "catalog deployment stopped: services depending on it stay undeployed");
                        return;
                    }
                    None => {
                        warn!(
                            project,
                            service, "catalog deployment stopped before the rollout finished"
                        );
                        return;
                    }
                }
            }
        }
        info!(project, "every catalog service is deployed");
    }

    /// The final status of a rollout; `None` on timeout, shutdown or a
    /// lookup failure.
    async fn wait_rollout(&self, id: zefir_domain::RolloutId) -> Option<RolloutStatus> {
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

/// The service body of a template service.
fn service_input(
    plan: &Plan<'_>,
    spec: &ServiceTemplate,
    plain_ctx: &Context<'_>,
) -> Result<ServiceInput, String> {
    let env = spec
        .env
        .iter()
        .map(|(k, v)| Ok((k.clone(), Some(render(v, plain_ctx)?))))
        .collect::<Result<_, String>>()?;
    let command = spec
        .command
        .as_ref()
        .map(|argv| argv.iter().map(|a| render(a, plain_ctx)).collect())
        .transpose()?;
    Ok(ServiceInput {
        source: SourceInput::Keep,
        name: Some(spec.name.clone()),
        image: spec.image.clone(),
        tier: Some(spec.tier.clone()),
        port: spec.public.then_some(spec.port),
        env,
        secrets: spec.secret_env.keys().cloned().collect(),
        probe: Some(ProbeInput {
            kind: match spec.probe.kind {
                crate::templates::ProbeKindTemplate::Http => "http".to_owned(),
                crate::templates::ProbeKindTemplate::Tcp => "tcp".to_owned(),
            },
            path: spec.probe.path.clone(),
            port: Some(spec.probe.port.unwrap_or(spec.port)),
            interval_ms: None,
            timeout_ms: None,
            healthy_threshold: None,
            unhealthy_threshold: None,
        }),
        stop_grace_secs: spec.stop_grace_secs,
        migrate_cmd: None,
        command,
        domains: if spec.public {
            plan.domain.iter().map(ToString::to_string).collect()
        } else {
            Vec::new()
        },
        placement: plan.node.as_ref().map_or(PlacementInput::Keep, |node| {
            PlacementInput::Set(format!("node:{node}"))
        }),
        volumes: Some(
            spec.volumes
                .iter()
                .map(|v| VolumeInput {
                    source: format!("{}-{}-{}", plan.project, spec.name, v.source),
                    target: v.target.clone(),
                    read_only: false,
                })
                .collect(),
        ),
        deploy_strategy: Some(spec.strategy.clone()),
    })
}

/// The connection details of a template service.
fn connection(
    spec: &ServiceTemplate,
    template: &crate::templates::ConnectionTemplate,
) -> Result<ServiceConnection, AppError> {
    let name = ServiceName::new(spec.name.as_str())?;
    let port = std::num::NonZeroU16::new(template.port.unwrap_or(spec.port))
        .ok_or_else(|| ValidationError::new("connection port", "0", "must be 1-65535"))?;
    // The variable holding exactly the password, if the service has one.
    let password_secret = template.password.as_ref().and_then(|password| {
        let exact = format!("${{secret.{password}}}");
        spec.secret_env
            .iter()
            .find(|(_, value)| **value == exact)
            .and_then(|(key, _)| zefir_domain::EnvKey::new(key.as_str()).ok())
    });
    let connection = ServiceConnection {
        scheme: template.scheme.clone(),
        username: template.user.clone(),
        port,
        database: template.database.clone(),
        params: template.params.clone(),
        password_secret,
        url_secret: Some(url_secret_key(&name)),
    };
    connection.validate()?;
    Ok(connection)
}

/// Generates every secret of a template with the operating system's RNG.
fn generate_secrets(
    specs: &BTreeMap<String, SecretSpec>,
) -> Result<BTreeMap<String, String>, AppError> {
    specs
        .iter()
        .map(|(name, spec)| Ok((name.clone(), generate(*spec)?)))
        .collect()
}

/// A random string of `spec.length` characters of its alphabet, drawn by
/// rejection sampling so every character is equally likely.
pub(crate) fn generate(spec: SecretSpec) -> Result<String, AppError> {
    let alphabet = spec.charset.alphabet();
    let len = u8::try_from(alphabet.len()).unwrap_or(u8::MAX);
    // The largest multiple of the alphabet size that fits in a byte.
    let limit = u8::MAX - (u8::MAX % len);
    let mut out = String::with_capacity(usize::from(spec.length));
    let mut buf = [0_u8; 64];
    while out.len() < usize::from(spec.length) {
        getrandom::fill(&mut buf)
            .map_err(|e| AppError::Internal(format!("random generator failed: {e}")))?;
        for b in buf {
            if b < limit && out.len() < usize::from(spec.length) {
                out.push(char::from(alphabet[usize::from(b % len)]));
            }
        }
    }
    debug_assert!(spec.charset != Charset::Hex || out.bytes().all(|b| b.is_ascii_hexdigit()));
    Ok(out)
}

/// The generated secrets with where they are used, in name order.
fn describe_secrets(
    template: &Template,
    secrets: BTreeMap<String, String>,
) -> Vec<GeneratedSecret> {
    secrets
        .into_iter()
        .map(|(name, value)| {
            let needle = format!("${{secret.{name}}}");
            let used_by = template
                .services
                .iter()
                .flat_map(|s| {
                    s.secret_env
                        .iter()
                        .filter(|(_, v)| v.contains(&needle))
                        .map(move |(k, _)| format!("{}/{k}", s.name))
                })
                .collect();
            GeneratedSecret {
                name,
                value: Zeroizing::new(value),
                used_by,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    #[test]
    fn generated_secrets_have_the_length_and_alphabet_asked_for() {
        for charset in [Charset::Alphanumeric, Charset::Hex, Charset::Base64url] {
            let spec = SecretSpec {
                length: 100,
                charset,
            };
            let a = generate(spec).unwrap();
            let b = generate(spec).unwrap();
            assert_eq!(a.len(), 100);
            assert!(a.bytes().all(|c| charset.alphabet().contains(&c)), "{a}");
            assert_ne!(a, b, "values are random");
        }
    }
}
