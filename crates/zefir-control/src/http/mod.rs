//! The HTTP API (axum). Handlers only translate between HTTP and the use cases in
//! [`crate::app`].
//!
//! - `GET /healthz`: liveness, unauthenticated.
//! - `GET /install.sh`: the node installer ([`INSTALL_SCRIPT`]),
//!   unauthenticated.
//! - `POST /api/v1/hooks/deploy/{project}/{service}`: signed deploy webhook
//!   (HMAC-SHA256, see [`crate::webhook`]).
//! - `POST /api/v1/hooks/github`, `GET /api/v1/github/{callback,setup}`: the
//!   GitHub App webhook and browser callbacks ([`github`], plan 0009).
//! - `GET /api/v1/auth/status`, `POST /api/v1/auth/{setup,login}`: dashboard
//!   sign-in ([`auth`]).
//! - Everything else under `/api/v1` requires `Authorization: Bearer <token>` or
//!   a session cookie (plus the CSRF token on unsafe methods), with a minimum
//!   scope per route (see [`router`]), including the monitoring
//!   endpoints ([`monitoring`]), the live event stream `GET /api/v1/events`
//!   and service logs (Server-Sent Events), and Priority Shedding ([`shedding`]:
//!   `/api/v1/shedding/{status,policy,release-all,pause,resume}`), the fleet
//!   ([`nodes`]: `/api/v1/nodes`, one node and its metrics, health and
//!   shedding under `/api/v1/nodes/{node}/…`), node enrollment tokens,
//!   tags and revocation, and the self-update ([`updates`]:
//!   `/api/v1/update`, `/api/v1/update/{check,settings,apply}`).
//!
//! - Every other path serves the embedded [`dashboard`] (an SPA: unknown paths
//!   get its `index.html`; unknown `/api/…` paths answer `404`).
//!
//! - Database backups ([`backups`], plan 0011).
//!
//! See `docs/api.md` for the full reference.

pub mod admin;
pub mod auth;
pub mod backups;
mod compose;
pub mod dashboard;
pub mod dto;
mod error;
mod github;
mod logs;
pub mod monitoring;
mod nodes;
pub mod shedding;
pub mod updates;

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, OriginalUri, Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};

use self::monitoring as mon;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use zefir_domain::{
    Actor, ActorKind, DeployTrigger, DeploymentId, ReleaseId, RolloutId, Scope, SecretValue,
};

use self::auth::Client;
use self::dto::{
    DeploymentDto, EventDto, InstantiationDto, ProjectDto, RegistryDto, ReleaseDto, RolloutDto,
    SecretDto, ServiceDto, ServiceRefDto, TemplateDto,
};
pub use self::error::ApiError;
use crate::app::{
    AppError, AuditEvent, ControlPlane, Credentials, DeployTargets, InstantiateInput,
    MAX_HOOK_BYTES, Principal, ProjectInput, ProjectUpdate, Rollout, SecretTarget, ServiceInput,
};
use crate::webhook::{SIGNATURE_HEADER, TIMESTAMP_HEADER};

type AppState = Arc<ControlPlane>;

/// The node installer, `deploy/install.sh`, compiled into the binary and
/// served at `GET /install.sh` so a new node can run
/// `curl -fsSL https://<control-plane>/install.sh | sh -s -- …` (the
/// `install_command` of an enrollment token). It holds no secret.
pub const INSTALL_SCRIPT: &str = include_str!("../../../../deploy/install.sh");

/// `GET /install.sh`: plain text, so it can be read in a browser before it is
/// piped into a shell; revalidated so an upgraded server serves its own copy.
async fn install_script() -> Response {
    (
        [
            (header::CONTENT_TYPE, "text/plain; charset=utf-8"),
            (header::CACHE_CONTROL, "no-cache"),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        INSTALL_SCRIPT,
    )
        .into_response()
}
type ApiResult<T> = Result<T, ApiError>;

/// Builds the API router, with the embedded [`dashboard`] as its fallback.
///
/// Every authenticated route requires a minimum [`Scope`]: `read` for reads and
/// the caller's own session (`/auth/*`, `/users/me/password`), `deploy` for
/// deployments, rollbacks, start/stop/restart and backing up now, and `admin` for everything
/// else (catalog, secrets, registry credentials, webhook secrets, alert channels, shedding, users,
/// tokens, node enrollment, tags and revocation, a node's shedding, the
/// audit log, and checking for and applying updates). The update status is
/// `read`. Mutating requests are recorded in the audit log.
///
/// Node-level reads and actions without a node (`/metrics/host`, `/health`,
/// `/shedding/…`) target the default node (the local node, or the only one)
/// and answer `400` "specify a node" when there is none to choose; `?node=`
/// (or `/nodes/{node}/…`) names the node. Service start/stop/restart,
/// metrics, health and logs take `?node=` too.
pub fn router(app: Arc<ControlPlane>) -> Router {
    const SVC: &str = "/projects/{project}/services/{service}";
    let read = Router::new()
        .route("/projects", get(list_projects))
        .route("/projects/{project}", get(get_project))
        .route("/projects/{project}/secrets", get(list_project_secrets))
        .route("/projects/{project}/services", get(list_services))
        .route(SVC, get(get_service))
        .route(&format!("{SVC}/secrets"), get(list_service_secrets))
        .route(&format!("{SVC}/deployments"), get(list_deployments))
        .route(&format!("{SVC}/releases"), get(list_releases))
        .route(&format!("{SVC}/logs"), get(logs::service_logs))
        .route(&format!("{SVC}/builds"), get(github::list))
        .route(
            &format!("{SVC}/backup-policies"),
            get(backups::list_policies),
        )
        .route(
            &format!("{SVC}/backup-suggestion"),
            get(backups::suggestion),
        )
        .route("/backup-destinations", get(backups::list_destinations))
        .route("/backups", get(backups::list))
        .route("/backups/{id}", get(backups::get))
        .route("/builds", get(github::recent))
        .route("/builds/{id}", get(github::get))
        .route("/builds/{id}/logs", get(github::logs))
        .route(&format!("{SVC}/metrics"), get(mon::service_metrics))
        .route(&format!("{SVC}/health"), get(mon::service_health))
        .route("/metrics/host", get(mon::host_metrics))
        .route("/health", get(mon::health))
        .route("/nodes", get(nodes::list_nodes))
        .route("/nodes/{node}", get(nodes::get_node))
        .route("/nodes/{node}/metrics", get(mon::node_metrics))
        .route("/nodes/{node}/health", get(mon::node_health))
        .route("/nodes/{node}/shedding/status", get(shedding::node_status))
        .route(
            "/nodes/{node}/shedding/policy",
            get(shedding::node_get_policy),
        )
        .route("/alerts", get(mon::alerts))
        .route("/alert-channels", get(mon::list_channels))
        .route("/alert-channels/{id}", get(mon::get_channel))
        .route("/events", get(mon::events))
        .route("/shedding/status", get(shedding::status))
        .route("/shedding/policy", get(shedding::get_policy))
        .route("/deployments", get(list_recent_deployments))
        .route("/deployments/{id}", get(get_deployment))
        .route("/deployments/{id}/events", get(deployment_events))
        .route("/rollouts/{id}", get(get_rollout))
        .route("/auth/logout", post(auth::logout))
        .route("/auth/session", get(auth::session))
        .route("/auth/sessions", get(auth::sessions))
        .route("/auth/sessions/{id}", delete(auth::revoke_session))
        .route("/users/me/password", put(admin::change_password))
        .route("/update", get(updates::status))
        .route_layer(middleware::from_fn_with_state(Scope::Read, require_scope));

    let deploy = Router::new()
        .route(&format!("{SVC}/deployments"), post(trigger_deploy))
        .route(&format!("{SVC}/rollback"), post(rollback))
        .route(&format!("{SVC}/start"), post(start_service))
        .route(&format!("{SVC}/stop"), post(stop_service))
        .route(&format!("{SVC}/restart"), post(restart_service))
        .route(&format!("{SVC}/builds"), post(github::trigger))
        .route("/backup-policies/{id}/run", post(backups::run_policy))
        .route_layer(middleware::from_fn_with_state(Scope::Deploy, require_scope));

    let admin = admin_routes(SVC).merge(backup_admin_routes(SVC));

    let authenticated = read
        .merge(deploy)
        .merge(admin)
        // Layers run outermost (last) first: authenticate, audit, then scope.
        .route_layer(middleware::from_fn_with_state(app.clone(), admin::audit))
        .route_layer(middleware::from_fn_with_state(app.clone(), authenticate));

    let api = Router::new()
        .route("/hooks/deploy/{project}/{service}", post(webhook_deploy))
        .route(
            "/hooks/github",
            post(github::webhook).layer(DefaultBodyLimit::max(MAX_HOOK_BYTES)),
        )
        .route("/github/callback", get(github::callback))
        .route("/github/setup", get(github::setup))
        .route("/auth/status", get(auth::status))
        .route("/auth/setup", post(auth::setup))
        .route("/auth/login", post(auth::login))
        .merge(authenticated);

    let dashboard = dashboard::Dashboard::embedded();
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .route("/install.sh", get(install_script))
        .nest("/api/v1", api)
        .fallback(move |request: Request| std::future::ready(dashboard.handle(&request)))
        .with_state(app)
}

/// The backup routes that need the `admin` scope: what is backed up, where to,
/// and everything that destroys data.
fn backup_admin_routes(svc: &str) -> Router<AppState> {
    Router::new()
        .route(
            &format!("{svc}/backup-policies"),
            post(backups::create_policy),
        )
        .route(
            "/backup-policies/{id}",
            put(backups::update_policy).delete(backups::delete_policy),
        )
        .route("/backup-destinations", post(backups::create_destination))
        .route(
            "/backup-destinations/{id}",
            put(backups::update_destination).delete(backups::delete_destination),
        )
        .route("/backups/{id}", delete(backups::delete))
        .route("/backups/{id}/restore", post(backups::restore))
        .route_layer(middleware::from_fn_with_state(Scope::Admin, require_scope))
}

/// The routes that need the `admin` scope; `svc` is the service path.
fn admin_routes(svc: &str) -> Router<AppState> {
    Router::new()
        .route("/projects", post(create_project))
        .route(
            "/projects/{project}",
            patch(update_project).delete(delete_project),
        )
        .route(
            "/projects/{project}/secrets/{key}",
            put(set_project_secret).delete(delete_project_secret),
        )
        .route("/projects/{project}/services", post(create_service))
        .route(svc, put(update_service).delete(delete_service))
        .route(
            &format!("{svc}/secrets/{{key}}"),
            put(set_service_secret).delete(delete_service_secret),
        )
        .route(
            &format!("{svc}/webhook-secret"),
            post(rotate_webhook_secret),
        )
        .route("/alert-channels", post(mon::create_channel))
        .route(
            "/alert-channels/{id}",
            patch(mon::update_channel).delete(mon::delete_channel),
        )
        .route("/alert-channels/{id}/test", post(mon::test_channel))
        .route(
            "/shedding/policy",
            put(shedding::put_policy).delete(shedding::reset_policy),
        )
        .route("/shedding/release-all", post(shedding::release_all))
        .route("/shedding/pause", post(shedding::pause))
        .route("/shedding/resume", post(shedding::resume))
        .route(
            "/nodes/{node}/shedding/policy",
            put(shedding::node_put_policy).delete(shedding::node_reset_policy),
        )
        .route(
            "/nodes/{node}/shedding/release-all",
            post(shedding::node_release_all),
        )
        .route("/nodes/{node}/shedding/pause", post(shedding::node_pause))
        .route("/nodes/{node}/shedding/resume", post(shedding::node_resume))
        .route("/users", get(admin::list_users).post(admin::create_user))
        .route(
            "/users/{id}",
            patch(admin::update_user).delete(admin::delete_user),
        )
        .route("/tokens", get(admin::list_tokens).post(admin::create_token))
        .route("/tokens/{id}", delete(admin::delete_token))
        .route(
            "/nodes/enroll-tokens",
            get(nodes::list_enroll_tokens).post(nodes::create_enroll_token),
        )
        .route(
            "/nodes/enroll-tokens/{id}",
            delete(nodes::delete_enroll_token),
        )
        .route("/nodes/{node}", delete(nodes::revoke_node))
        .route("/nodes/{node}/tags", put(nodes::set_node_tags))
        .route("/registries", get(list_registries))
        .route(
            "/registries/{host}",
            put(set_registry).delete(delete_registry),
        )
        .route("/audit", get(admin::audit_log))
        .route("/github", get(github::status))
        .route("/github/apps/manifest", post(github::manifest))
        .route("/github/apps/{id}", delete(github::delete_app))
        .route("/github/apps/{id}/install", post(github::install))
        .route("/github/apps/{id}/sync", post(github::sync))
        .route(
            "/github/installations/{id}/repositories",
            get(github::repositories),
        )
        .route("/github/installations/{id}/branches", get(github::branches))
        .route("/templates", get(list_templates))
        .route("/templates/{id}", get(get_template))
        .route("/templates/{id}/logo", get(template_logo))
        .route("/templates/{id}/instantiate", post(instantiate_template))
        .route(
            "/compose/preview",
            post(compose::preview).layer(DefaultBodyLimit::max(compose::MAX_REQUEST_BYTES)),
        )
        .route(
            "/compose/import",
            post(compose::import).layer(DefaultBodyLimit::max(compose::MAX_REQUEST_BYTES)),
        )
        .route("/update/check", post(updates::check))
        .route("/update/settings", put(updates::set_settings))
        .route("/update/apply", post(updates::apply))
        .route_layer(middleware::from_fn_with_state(Scope::Admin, require_scope))
}

/// `GET /templates`: the service catalog.
async fn list_templates(State(app): State<AppState>) -> ApiResult<Json<Vec<TemplateDto>>> {
    Ok(Json(
        app.templates()?.iter().map(TemplateDto::from).collect(),
    ))
}

/// `GET /templates/{id}`.
async fn get_template(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<TemplateDto>> {
    Ok(Json(TemplateDto::from(app.template(&id)?)))
}

/// `GET /templates/{id}/logo`: the template's embedded SVG logo. Served with
/// a CSP that forbids any active content, although logos are checked to be
/// inert when the catalog loads.
async fn template_logo(State(app): State<AppState>, Path(id): Path<String>) -> ApiResult<Response> {
    let template = app.template(&id)?;
    let svg = crate::templates::logo_svg(&template.logo)
        .ok_or_else(|| AppError::NotFound(format!("logo of template `{id}`")))?;
    Ok((
        [
            (header::CONTENT_TYPE, "image/svg+xml"),
            (header::CACHE_CONTROL, "private, max-age=86400"),
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; style-src 'unsafe-inline'; sandbox",
            ),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        ],
        svg,
    )
        .into_response())
}

/// `POST /templates/{id}/instantiate`: creates a project from a template.
/// The response is the only place the generated secrets are ever shown.
async fn instantiate_template(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<InstantiateInput>,
) -> ApiResult<Response> {
    let instantiation = app.instantiate_template(&id, input).await?;
    Ok((
        StatusCode::CREATED,
        [(header::CACHE_CONTROL, "no-store")],
        Json(InstantiationDto::from(&instantiation)),
    )
        .into_response())
}

/// Authenticates the request (`401` otherwise) by its bearer token or, without
/// an `Authorization` header, its session cookie, and makes its [`Principal`]
/// available to the next layers and handlers as a request extension. Unsafe
/// requests authenticated by a cookie must pass the CSRF check (`403`).
async fn authenticate(
    State(app): State<AppState>,
    mut request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let headers = request.headers();
    let options = app.auth_options();
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok());
    let credentials = Credentials {
        authorization,
        session: auth::session_cookie(headers, options),
    };
    let principal = app.authenticate(credentials).await?;
    if let Principal::Session { session, .. } = &principal
        && !request.method().is_safe()
    {
        auth::check_csrf(headers, &session.csrf_token, options)?;
    }
    request.extensions_mut().insert(principal);
    Ok(next.run(request).await)
}

/// Answers `403` unless the request's [`Principal`] holds the route's scope.
async fn require_scope(
    State(required): State<Scope>,
    request: Request,
    next: Next,
) -> Result<Response, ApiError> {
    request
        .extensions()
        .get::<Principal>()
        .ok_or_else(|| AppError::Unauthorized("no principal".to_owned()))?
        .require(required)?;
    Ok(next.run(request).await)
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

// --- Webhook -------------------------------------------------------------------

async fn webhook_deploy(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Client(client): Client,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<impl IntoResponse> {
    let rollout = app
        .webhook_deploy(
            &project,
            &service,
            header_str(&headers, TIMESTAMP_HEADER),
            header_str(&headers, SIGNATURE_HEADER),
            &body,
        )
        .await?;
    let response = accepted(&rollout)?;
    let deployment = first(&rollout)?;
    // Rejected webhooks are only logged: recording them would let anyone fill
    // the audit log.
    app.record(AuditEvent {
        actor: Actor {
            kind: ActorKind::Webhook,
            id: Some(deployment.service_id.to_string()),
            name: Some(format!("{project}/{service}")),
        },
        action: "service.deploy".to_owned(),
        target: uri.path().to_owned(),
        ip: client.ip,
        status: Some(StatusCode::ACCEPTED.as_u16()),
        details: json!({
            "deployment_id": deployment.id.to_string(),
            "rollout_id": rollout.id.to_string(),
        }),
    })
    .await;
    Ok(response)
}

/// The deployment on the first node of a queued rollout (it has at least one).
fn first(rollout: &Rollout) -> Result<&zefir_domain::Deployment, ApiError> {
    rollout.first().ok_or_else(|| {
        AppError::Internal(format!("rollout {} has no deployment", rollout.id)).into()
    })
}

/// The `202` answer to a deploy, rollback or webhook: the deployment on the
/// first node (by name) at the top level, as before rollouts existed, plus the
/// whole rollout.
fn accepted(rollout: &Rollout) -> Result<(StatusCode, Json<Value>), ApiError> {
    let deployment = first(rollout)?;
    let deployments: Vec<Value> = rollout
        .deployments
        .iter()
        .map(|d| {
            json!({
                "deployment_id": d.deployment.id.to_string(),
                "node": d.node.as_ref().map(ToString::to_string),
                "status": d.deployment.status.as_str(),
                "error": d.deployment.error,
                "url": format!("/api/v1/deployments/{}", d.deployment.id),
            })
        })
        .collect();
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "deployment_id": deployment.id.to_string(),
            "status": deployment.status.as_str(),
            "url": format!("/api/v1/deployments/{}", deployment.id),
            "rollout": {
                "id": rollout.id.to_string(),
                "status": rollout.status().as_str(),
                "url": format!("/api/v1/rollouts/{}", rollout.id),
                "deployments": deployments,
            },
        })),
    ))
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

async fn update_project(
    State(app): State<AppState>,
    Path(project): Path<String>,
    Json(input): Json<ProjectUpdate>,
) -> ApiResult<Json<ProjectDto>> {
    Ok(Json((&app.update_project(&project, input).await?).into()))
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
        let source = app.service_source(service.id).await?;
        services.push(ServiceDto::new(&service, &domains).with_source(source.as_ref()));
    }
    Ok(Json(services))
}

async fn create_service(
    State(app): State<AppState>,
    Path(project): Path<String>,
    Json(input): Json<ServiceInput>,
) -> ApiResult<(StatusCode, Json<ServiceDto>)> {
    let (service, domains) = app.create_service(&project, input).await?;
    let source = app.service_source(service.id).await?;
    Ok((
        StatusCode::CREATED,
        Json(ServiceDto::new(&service, &domains).with_source(source.as_ref())),
    ))
}

/// One service, with each placed node's view of it (`instances`).
async fn get_service(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
) -> ApiResult<Json<ServiceDto>> {
    let (service, domains) = app.service(&project, &service).await?;
    let instances = app.instances(&service).await?;
    let source = app.service_source(service.id).await?;
    let mut dto = ServiceDto::new(&service, &domains).with_source(source.as_ref());
    dto.instances = Some(instances.iter().map(Into::into).collect());
    Ok(Json(dto))
}

async fn update_service(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Json(input): Json<ServiceInput>,
) -> ApiResult<Json<ServiceDto>> {
    let (service, domains) = app.update_service(&project, &service, input).await?;
    let source = app.service_source(service.id).await?;
    Ok(Json(
        ServiceDto::new(&service, &domains).with_source(source.as_ref()),
    ))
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
    Query(query): Query<mon::NodeQuery>,
) -> ApiResult<StatusCode> {
    app.start_service(&project, &service, query.node.as_deref())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn stop_service(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Query(query): Query<mon::NodeQuery>,
) -> ApiResult<StatusCode> {
    app.stop_service(&project, &service, query.node.as_deref())
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn restart_service(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Query(query): Query<mon::NodeQuery>,
) -> ApiResult<StatusCode> {
    app.restart_service(&project, &service, query.node.as_deref())
        .await?;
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

// --- Registry credentials ------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RegistryBody {
    username: String,
    password: String,
}

async fn list_registries(State(app): State<AppState>) -> ApiResult<Json<Vec<RegistryDto>>> {
    Ok(Json(
        app.registry_credentials()
            .await?
            .iter()
            .map(Into::into)
            .collect(),
    ))
}

async fn set_registry(
    State(app): State<AppState>,
    Path(host): Path<String>,
    Json(body): Json<RegistryBody>,
) -> ApiResult<Json<RegistryDto>> {
    let credential = app
        .set_registry_credential(&host, &body.username, SecretValue::new(body.password))
        .await?;
    Ok(Json((&credential).into()))
}

async fn delete_registry(
    State(app): State<AppState>,
    Path(host): Path<String>,
) -> ApiResult<StatusCode> {
    app.delete_registry_credential(&host).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Deployments ---------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct DeployBody {
    image: String,
    /// Narrows the nodes of the rollout, like a webhook's `targets`.
    #[serde(default)]
    targets: Option<DeployTargets>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RollbackBody {
    release_id: Option<String>,
    /// Narrows the nodes of the rollout, like a webhook's `targets`.
    #[serde(default)]
    targets: Option<DeployTargets>,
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
    let targets = DeployTargets::parse_optional(body.targets.as_ref()).map_err(AppError::from)?;
    let rollout = app
        .deploy_to(
            &project,
            &service,
            &body.image,
            DeployTrigger::Manual,
            &targets,
        )
        .await?;
    accepted(&rollout)
}

async fn rollback(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    body: Option<Json<RollbackBody>>,
) -> ApiResult<impl IntoResponse> {
    let body = body.map(|Json(b)| b).unwrap_or_default();
    let release = body
        .release_id
        .map(|id| id.parse::<ReleaseId>())
        .transpose()
        .map_err(AppError::from)?;
    let targets = DeployTargets::parse_optional(body.targets.as_ref()).map_err(AppError::from)?;
    let rollout = app
        .rollback_to(&project, &service, release, &targets)
        .await?;
    accepted(&rollout)
}

async fn list_deployments(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Vec<DeploymentDto>>> {
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let deployments = app.deployments(&project, &service, limit).await?;
    let names = app.node_names().await?;
    Ok(Json(
        deployments
            .iter()
            .map(|deployment| DeploymentDto::named(deployment, &names))
            .collect(),
    ))
}

async fn list_recent_deployments(
    State(app): State<AppState>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Vec<DeploymentDto>>> {
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    let recent = app.recent_deployments(limit).await?;
    let names = app.node_names().await?;
    Ok(Json(
        recent
            .iter()
            .map(|(deployment, service)| {
                let mut dto = DeploymentDto::named(deployment, &names);
                dto.service = Some(ServiceRefDto::from(service));
                dto
            })
            .collect(),
    ))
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
    let names = app.node_names().await?;
    let mut dto = DeploymentDto::named(&deployment, &names);
    dto.image = Some(release.pinned_image().to_string());
    Ok(Json(dto))
}

async fn get_rollout(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<RolloutDto>> {
    let id: RolloutId = id
        .parse()
        .map_err(|e: zefir_domain::ValidationError| ApiError(e.into()))?;
    let (rollout, release, service) = app.rollout(id).await?;
    Ok(Json(RolloutDto::new(&rollout, &release, &service)))
}

async fn deployment_events(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Vec<EventDto>>> {
    let events = app.deployment_events(deployment_id(&id)?).await?;
    Ok(Json(events.iter().map(Into::into).collect()))
}
