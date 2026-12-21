//! The HTTP API (axum). Handlers only translate between HTTP and the use cases in
//! [`crate::app`].
//!
//! - `GET /healthz`: liveness, unauthenticated.
//! - `POST /api/v1/hooks/deploy/{project}/{service}`: signed deploy webhook
//!   (HMAC-SHA256, see [`crate::webhook`]).
//! - Everything else under `/api/v1` requires `Authorization: Bearer <token>`,
//!   including the monitoring endpoints ([`monitoring`]) and the live event
//!   stream `GET /api/v1/events` (Server-Sent Events) and Priority Shedding
//!   ([`shedding`]: `/api/v1/shedding/{status,policy,release-all,pause,resume}`).
//!
//! See `docs/api.md` for the full reference.

pub mod dto;
mod error;
pub mod monitoring;
pub mod shedding;

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};

use self::monitoring as mon;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use zefir_domain::{DeployTrigger, DeploymentId, ReleaseId, SecretValue};

use self::dto::{DeploymentDto, EventDto, ProjectDto, ReleaseDto, SecretDto, ServiceDto};
pub use self::error::ApiError;
use crate::app::{AppError, ControlPlane, ProjectInput, SecretTarget, ServiceInput};
use crate::webhook::{SIGNATURE_HEADER, TIMESTAMP_HEADER};

type AppState = Arc<ControlPlane>;
type ApiResult<T> = Result<T, ApiError>;

/// Builds the API router.
pub fn router(app: Arc<ControlPlane>) -> Router {
    let authenticated = Router::new()
        .route("/projects", get(list_projects).post(create_project))
        .route(
            "/projects/{project}",
            get(get_project).delete(delete_project),
        )
        .route("/projects/{project}/secrets", get(list_project_secrets))
        .route(
            "/projects/{project}/secrets/{key}",
            put(set_project_secret).delete(delete_project_secret),
        )
        .route(
            "/projects/{project}/services",
            get(list_services).post(create_service),
        )
        .route(
            "/projects/{project}/services/{service}",
            get(get_service).put(update_service).delete(delete_service),
        )
        .route(
            "/projects/{project}/services/{service}/secrets",
            get(list_service_secrets),
        )
        .route(
            "/projects/{project}/services/{service}/secrets/{key}",
            put(set_service_secret).delete(delete_service_secret),
        )
        .route(
            "/projects/{project}/services/{service}/webhook-secret",
            post(rotate_webhook_secret),
        )
        .route(
            "/projects/{project}/services/{service}/deployments",
            get(list_deployments).post(trigger_deploy),
        )
        .route(
            "/projects/{project}/services/{service}/releases",
            get(list_releases),
        )
        .route(
            "/projects/{project}/services/{service}/rollback",
            post(rollback),
        )
        .route(
            "/projects/{project}/services/{service}/start",
            post(start_service),
        )
        .route(
            "/projects/{project}/services/{service}/stop",
            post(stop_service),
        )
        .route(
            "/projects/{project}/services/{service}/restart",
            post(restart_service),
        )
        .route(
            "/projects/{project}/services/{service}/metrics",
            get(mon::service_metrics),
        )
        .route(
            "/projects/{project}/services/{service}/health",
            get(mon::service_health),
        )
        .route("/metrics/host", get(mon::host_metrics))
        .route("/health", get(mon::health))
        .route("/nodes", get(mon::nodes))
        .route("/alerts", get(mon::alerts))
        .route(
            "/alert-channels",
            get(mon::list_channels).post(mon::create_channel),
        )
        .route(
            "/alert-channels/{id}",
            get(mon::get_channel)
                .patch(mon::update_channel)
                .delete(mon::delete_channel),
        )
        .route("/alert-channels/{id}/test", post(mon::test_channel))
        .route("/events", get(mon::events))
        .route("/shedding/status", get(shedding::status))
        .route(
            "/shedding/policy",
            get(shedding::get_policy)
                .put(shedding::put_policy)
                .delete(shedding::reset_policy),
        )
        .route("/shedding/release-all", post(shedding::release_all))
        .route("/shedding/pause", post(shedding::pause))
        .route("/shedding/resume", post(shedding::resume))
        .route("/deployments/{id}", get(get_deployment))
        .route("/deployments/{id}/events", get(deployment_events))
        .route_layer(middleware::from_fn_with_state(app.clone(), require_token));

    let api = Router::new()
        .route("/hooks/deploy/{project}/{service}", post(webhook_deploy))
        .merge(authenticated);

    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .nest("/api/v1", api)
        .with_state(app)
}

async fn require_token(
    State(app): State<AppState>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    app.authenticate(authorization).await?;
    Ok(next.run(request).await)
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

// --- Webhook -------------------------------------------------------------------

async fn webhook_deploy(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<impl IntoResponse> {
    let deployment = app
        .webhook_deploy(
            &project,
            &service,
            header_str(&headers, TIMESTAMP_HEADER),
            header_str(&headers, SIGNATURE_HEADER),
            &body,
        )
        .await?;
    Ok(accepted(&deployment))
}

fn accepted(deployment: &zefir_domain::Deployment) -> (StatusCode, Json<Value>) {
    (
        StatusCode::ACCEPTED,
        Json(json!({
            "deployment_id": deployment.id.to_string(),
            "status": deployment.status.as_str(),
            "url": format!("/api/v1/deployments/{}", deployment.id),
        })),
    )
}

// --- Projects ------------------------------------------------------------------

async fn list_projects(State(app): State<AppState>) -> ApiResult<Json<Vec<ProjectDto>>> {
    Ok(Json(app.projects().await?.iter().map(Into::into).collect()))
}

async fn create_project(
    State(app): State<AppState>,
    Json(input): Json<ProjectInput>,
) -> ApiResult<(StatusCode, Json<ProjectDto>)> {
    let project = app.create_project(input).await?;
    Ok((StatusCode::CREATED, Json((&project).into())))
}

async fn get_project(
    State(app): State<AppState>,
    Path(project): Path<String>,
) -> ApiResult<Json<ProjectDto>> {
    Ok(Json((&app.project(&project).await?).into()))
}

async fn delete_project(
    State(app): State<AppState>,
    Path(project): Path<String>,
) -> ApiResult<StatusCode> {
    app.delete_project(&project).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Services ------------------------------------------------------------------

async fn list_services(
    State(app): State<AppState>,
    Path(project): Path<String>,
) -> ApiResult<Json<Vec<ServiceDto>>> {
    let mut services = Vec::new();
    for service in app.services(&project).await? {
        let (service, domains) = app.service(&project, service.name.as_str()).await?;
        services.push(ServiceDto::new(&service, &domains));
    }
    Ok(Json(services))
}

async fn create_service(
    State(app): State<AppState>,
    Path(project): Path<String>,
    Json(input): Json<ServiceInput>,
) -> ApiResult<(StatusCode, Json<ServiceDto>)> {
    let (service, domains) = app.create_service(&project, input).await?;
    Ok((
        StatusCode::CREATED,
        Json(ServiceDto::new(&service, &domains)),
    ))
}

async fn get_service(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
) -> ApiResult<Json<ServiceDto>> {
    let (service, domains) = app.service(&project, &service).await?;
    Ok(Json(ServiceDto::new(&service, &domains)))
}

async fn update_service(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Json(input): Json<ServiceInput>,
) -> ApiResult<Json<ServiceDto>> {
    let (service, domains) = app.update_service(&project, &service, input).await?;
    Ok(Json(ServiceDto::new(&service, &domains)))
}

async fn delete_service(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    app.delete_service(&project, &service).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn start_service(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    app.start_service(&project, &service).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn stop_service(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    app.stop_service(&project, &service).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn restart_service(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    app.restart_service(&project, &service).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn rotate_webhook_secret(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let secret = app.rotate_webhook_secret(&project, &service).await?;
    Ok(Json(json!({
        "secret": secret.as_str(),
        "note": "store this secret in your CI now; it cannot be shown again",
    })))
}

// --- Secrets -------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct SecretBody {
    value: String,
}

fn secrets_json(secrets: &[zefir_domain::Secret]) -> Json<Vec<SecretDto>> {
    Json(secrets.iter().map(Into::into).collect())
}

async fn list_project_secrets(
    State(app): State<AppState>,
    Path(project): Path<String>,
) -> ApiResult<Json<Vec<SecretDto>>> {
    Ok(secrets_json(
        &app.secrets(SecretTarget::Project(&project)).await?,
    ))
}

async fn set_project_secret(
    State(app): State<AppState>,
    Path((project, key)): Path<(String, String)>,
    Json(body): Json<SecretBody>,
) -> ApiResult<Json<SecretDto>> {
    let secret = app
        .set_secret(
            SecretTarget::Project(&project),
            &key,
            SecretValue::new(body.value),
        )
        .await?;
    Ok(Json((&secret).into()))
}

async fn delete_project_secret(
    State(app): State<AppState>,
    Path((project, key)): Path<(String, String)>,
) -> ApiResult<StatusCode> {
    app.delete_secret(SecretTarget::Project(&project), &key)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn list_service_secrets(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
) -> ApiResult<Json<Vec<SecretDto>>> {
    Ok(secrets_json(
        &app.secrets(SecretTarget::Service(&project, &service))
            .await?,
    ))
}

async fn set_service_secret(
    State(app): State<AppState>,
    Path((project, service, key)): Path<(String, String, String)>,
    Json(body): Json<SecretBody>,
) -> ApiResult<Json<SecretDto>> {
    let secret = app
        .set_secret(
            SecretTarget::Service(&project, &service),
            &key,
            SecretValue::new(body.value),
        )
        .await?;
    Ok(Json((&secret).into()))
}

async fn delete_service_secret(
    State(app): State<AppState>,
    Path((project, service, key)): Path<(String, String, String)>,
) -> ApiResult<StatusCode> {
    app.delete_secret(SecretTarget::Service(&project, &service), &key)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Deployments ---------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeployBody {
    image: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RollbackBody {
    release_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ListQuery {
    limit: Option<usize>,
}

async fn trigger_deploy(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Json(body): Json<DeployBody>,
) -> ApiResult<impl IntoResponse> {
    let deployment = app
        .deploy(&project, &service, &body.image, DeployTrigger::Manual)
        .await?;
    Ok(accepted(&deployment))
}

async fn rollback(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    body: Option<Json<RollbackBody>>,
) -> ApiResult<impl IntoResponse> {
    let release = body
        .and_then(|Json(b)| b.release_id)
        .map(|id| id.parse::<ReleaseId>())
        .transpose()
        .map_err(AppError::from)?;
    let deployment = app.rollback(&project, &service, release).await?;
    Ok(accepted(&deployment))
}

async fn list_deployments(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Vec<DeploymentDto>>> {
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let deployments = app.deployments(&project, &service, limit).await?;
    Ok(Json(deployments.iter().map(Into::into).collect()))
}

async fn list_releases(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
) -> ApiResult<Json<Vec<ReleaseDto>>> {
    let releases = app.releases(&project, &service).await?;
    Ok(Json(releases.iter().map(Into::into).collect()))
}

fn deployment_id(raw: &str) -> Result<DeploymentId, ApiError> {
    raw.parse()
        .map_err(|e: zefir_domain::ValidationError| ApiError(e.into()))
}

async fn get_deployment(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<DeploymentDto>> {
    let (deployment, release) = app.deployment(deployment_id(&id)?).await?;
    let mut dto = DeploymentDto::from(&deployment);
    dto.image = Some(release.pinned_image().to_string());
    Ok(Json(dto))
}

async fn deployment_events(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<EventDto>>> {
    let events = app.deployment_events(deployment_id(&id)?).await?;
    Ok(Json(events.iter().map(Into::into).collect()))
}
