//! GitHub sources and builds (plan 0009):
//!
//! - `POST /api/v1/hooks/github`: GitHub App webhook (HMAC-SHA256 with the
//!   App's webhook secret, replay protection by delivery id), public.
//! - `GET /api/v1/github/callback` and `GET /api/v1/github/setup`: the
//!   browser's return from GitHub after creating or installing the App,
//!   public and guarded by a one-time `state`; they redirect to the
//!   dashboard's Settings → Git sources.
//! - `GET /api/v1/github` and `/github/apps/…`, `/github/installations/…`:
//!   the Apps, their installations, repositories and branches (admin).
//! - `POST …/services/{service}/builds` (deploy), `GET …/services/{service}/builds`,
//!   `GET /builds`, `GET /builds/{id}` and `GET /builds/{id}/logs` (Server-Sent
//!   Events) (read).

use std::convert::Infallible;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Extension, Json};
use futures_util::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use tracing::warn;
use zefir_domain::{Actor, ActorKind};

use super::auth::Client;
use super::dto::{BuildDto, GithubAppDto, RepositoryDto};
use super::{ApiResult, AppState, header_str};
use crate::app::{AppError, AuditEvent, GithubHook, HookOutcome, Principal, anonymous};
use crate::webhook::{
    GITHUB_DELIVERY_HEADER, GITHUB_EVENT_HEADER, GITHUB_SIGNATURE_HEADER, GITHUB_TARGET_HEADER,
};

/// Where the dashboard shows Git sources.
const SETTINGS_PAGE: &str = "/settings/git-sources";

/// A JSON body that may be empty (all its fields are optional).
fn optional_json<T: Default + serde::de::DeserializeOwned>(body: &[u8]) -> ApiResult<T> {
    if body.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(body)
        .map_err(|e| AppError::BadRequest(format!("invalid JSON body: {e}")).into())
}

// --- Webhook -----------------------------------------------------------------

/// `POST /hooks/github`.
pub(super) async fn webhook(
    State(app): State<AppState>,
    Client(client): Client,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> ApiResult<Response> {
    let hook = GithubHook {
        event: header_str(&headers, GITHUB_EVENT_HEADER),
        delivery: header_str(&headers, GITHUB_DELIVERY_HEADER),
        signature: header_str(&headers, GITHUB_SIGNATURE_HEADER),
        target: header_str(&headers, GITHUB_TARGET_HEADER),
        body: &body,
    };
    let outcome = app.github_webhook(hook).await?;
    Ok(match outcome {
        HookOutcome::Pong => (StatusCode::OK, Json(json!({ "status": "pong" }))).into_response(),
        HookOutcome::Duplicate => {
            (StatusCode::OK, Json(json!({ "status": "duplicate" }))).into_response()
        }
        HookOutcome::Synced => {
            (StatusCode::OK, Json(json!({ "status": "synced" }))).into_response()
        }
        HookOutcome::Ignored => StatusCode::NO_CONTENT.into_response(),
        HookOutcome::Builds(builds) => {
            for build in &builds {
                app.record(AuditEvent {
                    actor: Actor {
                        kind: ActorKind::Webhook,
                        id: Some(build.service_id.to_string()),
                        name: Some("github".to_owned()),
                    },
                    action: "github.push".to_owned(),
                    target: uri.path().to_owned(),
                    ip: client.ip.clone(),
                    status: Some(StatusCode::ACCEPTED.as_u16()),
                    details: json!({
                        "build_id": build.id.to_string(),
                        "commit": build.commit.sha.to_string(),
                        "branch": build.branch.to_string(),
                    }),
                })
                .await;
            }
            (
                StatusCode::ACCEPTED,
                Json(json!({
                    "status": "queued",
                    "builds": builds.iter().map(BuildDto::from).collect::<Vec<_>>(),
                })),
            )
                .into_response()
        }
    })
}

// --- Browser callbacks ---------------------------------------------------------

#[derive(Debug, Deserialize)]
pub(super) struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(super) struct SetupQuery {
    installation_id: Option<u64>,
    state: Option<String>,
}

/// A redirect to the Git sources page with `github=<outcome>`.
fn back(outcome: &str) -> Response {
    Redirect::to(&format!("{SETTINGS_PAGE}?github={outcome}")).into_response()
}

/// A fixed reason code for the dashboard (never GitHub's text).
fn reason(err: &AppError) -> &'static str {
    match err {
        AppError::Unauthorized(_) => "invalid-state",
        AppError::Conflict(_) => "already-connected",
        AppError::Upstream(_) | AppError::NotFound(_) => "github-refused",
        _ => "error",
    }
}

/// `GET /github/callback?code&state`: GitHub created the App.
pub(super) async fn callback(
    State(app): State<AppState>,
    Client(client): Client,
    Query(query): Query<CallbackQuery>,
) -> Response {
    let (Some(code), Some(state)) = (query.code.as_deref(), query.state.as_deref()) else {
        return back("error&reason=missing-code");
    };
    match app.github_callback(code, state).await {
        Ok(created) => {
            app.record(AuditEvent {
                actor: anonymous(Some("github")),
                action: "github.app_connected".to_owned(),
                target: "/api/v1/github/callback".to_owned(),
                ip: client.ip,
                status: Some(StatusCode::SEE_OTHER.as_u16()),
                details: json!({ "app": created.slug, "github_app_id": created.app_id }),
            })
            .await;
            back("connected")
        }
        Err(err) => {
            warn!(error = %err, "GitHub App manifest callback failed");
            back(&format!("error&reason={}", reason(&err)))
        }
    }
}

/// `GET /github/setup?installation_id&setup_action&state`: the App was
/// installed (or its installation changed).
pub(super) async fn setup(
    State(app): State<AppState>,
    Client(client): Client,
    Query(query): Query<SetupQuery>,
) -> Response {
    let Some(installation) = query.installation_id else {
        return back("error&reason=missing-installation");
    };
    match app.github_setup(installation, query.state.as_deref()).await {
        Ok(recorded) => {
            app.record(AuditEvent {
                actor: anonymous(Some("github")),
                action: "github.installation_added".to_owned(),
                target: "/api/v1/github/setup".to_owned(),
                ip: client.ip,
                status: Some(StatusCode::SEE_OTHER.as_u16()),
                details: json!({ "installation": recorded.id, "account": recorded.account }),
            })
            .await;
            back("installed")
        }
        Err(err) => {
            warn!(error = %err, "GitHub App setup callback not recorded");
            back(&format!("unverified&reason={}", reason(&err)))
        }
    }
}

// --- Management (admin) --------------------------------------------------------

/// `GET /github`: whether GitHub sources are available, the URLs GitHub
/// calls, and the connected Apps.
pub(super) async fn status(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    let origin = app.auth_options().public_origin.clone();
    let apps = match app.github_apps().await {
        Ok(apps) => Some(apps),
        Err(AppError::Unavailable(_)) => None,
        Err(err) => return Err(err.into()),
    };
    Ok(Json(json!({
        "enabled": apps.is_some(),
        "builds": app.builds_enabled(),
        "public_url": origin,
        "webhook_url": origin.as_ref().map(|o| format!("{o}/api/v1/hooks/github")),
        "apps": apps
            .unwrap_or_default()
            .iter()
            .map(GithubAppDto::from)
            .collect::<Vec<_>>(),
    })))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ManifestBody {
    #[serde(default)]
    organization: Option<String>,
}

/// `POST /github/apps/manifest`.
pub(super) async fn manifest(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    body: Bytes,
) -> ApiResult<Response> {
    let body: ManifestBody = optional_json(&body)?;
    let start = app
        .github_manifest(&principal, body.organization.as_deref())
        .await?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "post_url": start.post_url,
            "manifest": start.manifest,
            "state": start.state,
        })),
    )
        .into_response())
}

/// `POST /github/apps/{id}/install`.
pub(super) async fn install(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<Response> {
    let url = app.github_install_url(&principal, &id).await?;
    Ok((
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({ "url": url })),
    )
        .into_response())
}

/// `POST /github/apps/{id}/sync`.
pub(super) async fn sync(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<GithubAppDto>> {
    Ok(Json(GithubAppDto::from(&app.github_sync(&id).await?)))
}

/// `DELETE /github/apps/{id}`.
pub(super) async fn delete_app(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let removed = app.delete_github_app(&id).await?;
    Ok(Json(json!({
        "removed": removed.slug,
        "note": format!(
            "delete the App on GitHub too: {}",
            if removed.html_url.is_empty() { "Settings → Developer settings → GitHub Apps".to_owned() } else { removed.html_url }
        ),
    })))
}

/// `GET /github/installations/{id}/repositories`.
pub(super) async fn repositories(
    State(app): State<AppState>,
    Path(id): Path<u64>,
) -> ApiResult<Json<Vec<RepositoryDto>>> {
    Ok(Json(
        app.github_repositories(id)
            .await?
            .iter()
            .map(RepositoryDto::from)
            .collect(),
    ))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BranchesQuery {
    repository: String,
}

/// `GET /github/installations/{id}/branches?repository=owner/name`.
pub(super) async fn branches(
    State(app): State<AppState>,
    Path(id): Path<u64>,
    Query(query): Query<BranchesQuery>,
) -> ApiResult<Json<Vec<String>>> {
    Ok(Json(app.github_branches(id, &query.repository).await?))
}

// --- Builds --------------------------------------------------------------------

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BuildBody {
    /// A commit SHA or ref; the branch head when absent.
    #[serde(default)]
    commit: Option<String>,
    /// Deploy once built (default `true`).
    #[serde(default)]
    deploy: Option<bool>,
}

/// `POST /projects/{project}/services/{service}/builds`.
pub(super) async fn trigger(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    body: Bytes,
) -> ApiResult<(StatusCode, Json<BuildDto>)> {
    let body: BuildBody = optional_json(&body)?;
    let build = app
        .trigger_build(
            &project,
            &service,
            body.commit.as_deref(),
            body.deploy.unwrap_or(true),
        )
        .await?;
    Ok((StatusCode::ACCEPTED, Json(BuildDto::from(&build))))
}

#[derive(Debug, Deserialize)]
pub(super) struct ListQuery {
    limit: Option<usize>,
}

/// `GET /projects/{project}/services/{service}/builds`.
pub(super) async fn list(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Vec<BuildDto>>> {
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    Ok(Json(
        app.service_builds(&project, &service, limit)
            .await?
            .iter()
            .map(BuildDto::from)
            .collect(),
    ))
}

/// `GET /builds`.
pub(super) async fn recent(
    State(app): State<AppState>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Vec<BuildDto>>> {
    let limit = query.limit.unwrap_or(20).clamp(1, 100);
    Ok(Json(
        app.recent_builds(limit)
            .await?
            .iter()
            .map(BuildDto::from)
            .collect(),
    ))
}

/// `GET /builds/{id}`.
pub(super) async fn get(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<BuildDto>> {
    Ok(Json(BuildDto::from(&app.build(&id).await?)))
}

/// `GET /builds/{id}/logs`: `log` events (`{"line": …}`), the stored lines
/// then the live ones while the build runs, and one `end` event with the
/// build's final state.
pub(super) async fn logs(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let log = app.build_log(&id).await?;
    let log_event = |text: &str| {
        Event::default()
            .event("log")
            .data(json!({ "line": text }).to_string())
    };
    let existing: Vec<Result<Event, Infallible>> =
        log.lines.iter().map(|l| Ok(log_event(l))).collect();
    let state = (log.live, Some((app, id)));
    let live = futures_util::stream::unfold(state, move |(mut receiver, mut end)| async move {
        if let Some(rx) = receiver.as_mut() {
            match rx.recv().await {
                Ok(text) => {
                    return Some((
                        Ok(Event::default()
                            .event("log")
                            .data(json!({ "line": text }).to_string())),
                        (receiver, end),
                    ));
                }
                Err(RecvError::Lagged(skipped)) => {
                    return Some((
                        Ok(Event::default().event("log").data(
                            json!({ "line": format!("… {skipped} lines skipped") }).to_string(),
                        )),
                        (receiver, end),
                    ));
                }
                Err(RecvError::Closed) => {}
            }
        }
        let (app, id) = end.take()?;
        let data = match app.build(&id).await {
            Ok(build) => json!({
                "status": build.status.as_str(),
                "error": build.error,
                "rollout_id": build.rollout_id.map(|r| r.to_string()),
            }),
            Err(err) => json!({ "status": "unknown", "error": err.to_string() }),
        };
        Some((
            Ok(Event::default().event("end").data(data.to_string())),
            (None, None),
        ))
    });
    let events = futures_util::StreamExt::chain(futures_util::stream::iter(existing), live);
    Ok(Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}
