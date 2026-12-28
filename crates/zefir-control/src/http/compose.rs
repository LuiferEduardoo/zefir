//! Preview and import of Docker Compose files (`docs/compose.md`).

use std::collections::BTreeMap;

use axum::Json;
use axum::extract::State;
use axum::extract::rejection::JsonRejection;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use zefir_domain::compose::{ComposePlan, EnvFileUse, Finding, PlannedService, SecretReason};

use super::dto::{ProjectDto, ServiceDto};
use super::{ApiResult, AppState};
use crate::app::{ComposeImport, ComposeInput, ComposePreview};

/// The largest request, in bytes.
pub(super) const MAX_REQUEST_BYTES: usize = 1024 * 1024;

type Body = Result<Json<ComposeInput>, JsonRejection>;

/// The input, or an error that does not repeat it: serde's messages quote the
/// value they refuse.
fn input(body: Body) -> Result<ComposeInput, Response> {
    let rejection = match body {
        Ok(Json(input)) => return Ok(input),
        Err(rejection) => rejection,
    };
    let status = rejection.status();
    let message = if status == StatusCode::PAYLOAD_TOO_LARGE {
        "the request is larger than 1 MiB"
    } else {
        "the request does not have the form docs/compose.md describes"
    };
    Err((
        status,
        no_store(),
        Json(serde_json::json!({ "error": message })),
    )
        .into_response())
}

fn no_store() -> [(header::HeaderName, &'static str); 1] {
    [(header::CACHE_CONTROL, "no-store")]
}

/// `POST /compose/preview`.
pub(super) async fn preview(State(app): State<AppState>, body: Body) -> ApiResult<Response> {
    let input = match input(body) {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    let preview = app.preview_compose(input).await?;
    Ok((no_store(), Json(PreviewDto::from(&preview))).into_response())
}

/// `POST /compose/import`.
pub(super) async fn import(State(app): State<AppState>, body: Body) -> ApiResult<Response> {
    let input = match input(body) {
        Ok(input) => input,
        Err(response) => return Ok(response),
    };
    match app.import_compose(input).await? {
        ComposeImport::Created {
            project,
            services,
            deploy_order,
        } => {
            let body = ImportDto {
                project: ProjectDto::from(&project),
                services: services
                    .iter()
                    .map(|(service, domains)| ServiceDto::new(service, domains))
                    .collect(),
                deploy_order,
            };
            Ok((StatusCode::CREATED, no_store(), Json(body)).into_response())
        }
        ComposeImport::Blocked(plan) => {
            let body = BlockedDto {
                error: "the file cannot be imported as it is: see `findings`",
                findings: plan.findings.iter().map(FindingDto::from).collect(),
                hidden_findings: plan.hidden_findings,
            };
            Ok((StatusCode::BAD_REQUEST, no_store(), Json(body)).into_response())
        }
    }
}

#[derive(Serialize)]
struct ImportDto {
    project: ProjectDto,
    services: Vec<ServiceDto>,
    deploy_order: Vec<Vec<String>>,
}

#[derive(Serialize)]
struct BlockedDto {
    error: &'static str,
    findings: Vec<FindingDto>,
    hidden_findings: usize,
}

#[derive(Serialize)]
struct FindingDto {
    level: &'static str,
    code: &'static str,
    service: Option<String>,
    line: Option<usize>,
    params: BTreeMap<&'static str, String>,
    message: String,
}

impl From<&Finding> for FindingDto {
    fn from(finding: &Finding) -> Self {
        Self {
            level: finding.level.as_str(),
            code: finding.code.as_str(),
            service: finding.service.clone(),
            line: finding.line,
            params: finding.params.clone(),
            message: finding.message(),
        }
    }
}

#[derive(Serialize)]
struct PreviewDto {
    project: String,
    suggested_name: Option<String>,
    blocked: bool,
    digest: Option<String>,
    conflicts: Vec<String>,
    findings: Vec<FindingDto>,
    hidden_findings: usize,
    services: Vec<PlannedServiceDto>,
    skipped: Vec<String>,
    profiles: Vec<String>,
    deploy_order: Vec<Vec<String>>,
    internal_network: bool,
    env_files: Vec<EnvFileDto>,
    /// Relative paths that can start as empty volumes, and whether they do.
    empty_volumes: BTreeMap<String, bool>,
    /// Paths of the server, and whether they are confirmed.
    host_paths: BTreeMap<String, bool>,
}

impl From<&ComposePreview> for PreviewDto {
    fn from(preview: &ComposePreview) -> Self {
        let plan: &ComposePlan = &preview.plan;
        Self {
            project: preview.project.to_string(),
            suggested_name: plan.suggested_name.clone(),
            blocked: plan.is_blocked(),
            digest: preview.digest.clone(),
            conflicts: preview.conflicts.clone(),
            findings: plan.findings.iter().map(FindingDto::from).collect(),
            hidden_findings: plan.hidden_findings,
            services: plan.services.iter().map(PlannedServiceDto::from).collect(),
            skipped: plan.skipped.clone(),
            profiles: plan.profiles.iter().cloned().collect(),
            deploy_order: plan.levels.clone(),
            internal_network: plan.internal_network,
            env_files: plan.env_files.iter().map(EnvFileDto::from).collect(),
            empty_volumes: plan.relative_paths.clone(),
            host_paths: plan.host_paths.clone(),
        }
    }
}

#[derive(Serialize)]
struct EnvFileDto {
    path: String,
    required: bool,
    supplied: bool,
}

impl From<&EnvFileUse> for EnvFileDto {
    fn from(file: &EnvFileUse) -> Self {
        Self {
            path: file.path.clone(),
            required: file.required,
            supplied: file.supplied,
        }
    }
}

#[derive(Serialize)]
struct PlannedServiceDto {
    name: String,
    line: usize,
    image: Option<String>,
    /// `null` also when `command_hidden`.
    command: Option<Vec<String>>,
    command_hidden: bool,
    variables: Vec<VariableDto>,
    volumes: Vec<PlannedVolumeDto>,
    ports: Vec<u16>,
    port: Option<u16>,
    domains: Vec<String>,
    suggested_domains: Vec<String>,
    probe_port: Option<u16>,
    stop_grace_secs: Option<u64>,
    deploy_strategy: &'static str,
    depends_on: Vec<String>,
    inferred: Vec<String>,
}

#[derive(Serialize)]
struct PlannedVolumeDto {
    source: String,
    target: String,
    read_only: bool,
}

/// A variable. Its value is only there if nothing suggests a credential.
#[derive(Serialize)]
struct VariableDto {
    name: String,
    secret: bool,
    detected: Option<&'static str>,
    empty: bool,
    value: Option<String>,
}

impl From<&PlannedService> for PlannedServiceDto {
    fn from(service: &PlannedService) -> Self {
        let variables = service.variables.iter().map(|(name, variable)| {
            let open = !variable.secret && variable.detected.is_none();
            VariableDto {
                name: name.clone(),
                secret: variable.secret,
                detected: variable.detected.map(SecretReason::as_str),
                empty: variable.value.is_empty(),
                value: open.then(|| variable.value.to_string()),
            }
        });
        let volumes = service.volumes.iter().map(|volume| PlannedVolumeDto {
            source: volume.source.to_string(),
            target: volume.target.to_string(),
            read_only: volume.read_only,
        });
        Self {
            name: service.name.clone(),
            line: service.line,
            image: service.image.as_ref().map(ToString::to_string),
            command: service
                .command
                .clone()
                .filter(|_| !service.command_sensitive),
            command_hidden: service.command_sensitive,
            variables: variables.collect(),
            volumes: volumes.collect(),
            ports: service.ports.clone(),
            port: service.port,
            domains: service.domains.iter().map(ToString::to_string).collect(),
            suggested_domains: service.suggested_domains.clone(),
            probe_port: service.probe_port,
            stop_grace_secs: service.stop_grace_secs,
            deploy_strategy: service.strategy.as_str(),
            depends_on: service.depends_on.iter().cloned().collect(),
            inferred: service.inferred.iter().cloned().collect(),
        }
    }
}
