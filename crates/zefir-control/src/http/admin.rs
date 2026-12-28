//! Administration endpoints: users, API tokens and the audit log, plus the audit
//! middleware that records every mutating request. Payloads are documented in
//! `docs/api.md`.

use std::collections::BTreeSet;
use std::time::Duration;

use axum::extract::{MatchedPath, OriginalUri, Path, Query, Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{Value, json};
use zefir_domain::{ApiTokenId, Scope, SecretValue, UserId, ValidationError};

use super::auth::Client;
use super::dto::{AuditDto, TokenDto, UserDto};
use super::{ApiError, ApiResult, AppState};
use crate::app::{AppError, AuditEvent, NewToken, Principal};

/// Longest token lifetime accepted by `POST /tokens`.
const MAX_TTL_DAYS: u64 = 3650;

fn parse_id<T: std::str::FromStr<Err = ValidationError>>(raw: &str) -> Result<T, ApiError> {
    raw.parse().map_err(|e: ValidationError| ApiError(e.into()))
}

// --- Audit ---------------------------------------------------------------------

/// The audit action of a mutating request, from its method and route template
/// (`<resource>.<verb>`).
#[must_use]
pub fn action_for(method: &Method, route: &str) -> String {
    let route = route.strip_prefix("/api/v1").unwrap_or(route);
    let service = route.strip_prefix("/projects/{project}/services/{service}");
    let action = match (method.as_str(), route, service) {
        ("POST", "/projects", _) => "project.create",
        ("PATCH", "/projects/{project}", _) => "project.update",
        ("DELETE", "/projects/{project}", _) => "project.delete",
        ("PUT", "/projects/{project}/secrets/{key}", _) | ("PUT", _, Some("/secrets/{key}")) => {
            "secret.set"
        }
        ("DELETE", "/projects/{project}/secrets/{key}", _)
        | ("DELETE", _, Some("/secrets/{key}")) => "secret.delete",
        ("PUT", "/registries/{host}", _) => "registry.set",
        ("DELETE", "/registries/{host}", _) => "registry.delete",
        ("POST", "/projects/{project}/services", _) => "service.create",
        ("PUT", _, Some("")) => "service.update",
        ("DELETE", _, Some("")) => "service.delete",
        ("POST", _, Some("/deployments")) => "service.deploy",
        ("POST", _, Some("/rollback")) => "service.rollback",
        ("POST", _, Some("/start")) => "service.start",
        ("POST", _, Some("/stop")) => "service.stop",
        ("POST", _, Some("/restart")) => "service.restart",
        ("POST", _, Some("/webhook-secret")) => "webhook_secret.rotate",
        ("POST", _, Some("/builds")) => "service.build",
        ("POST", _, Some("/backup-policies")) => "backup_policy.create",
        ("PUT", "/backup-policies/{id}", _) => "backup_policy.update",
        ("DELETE", "/backup-policies/{id}", _) => "backup_policy.delete",
        ("POST", "/backup-policies/{id}/run", _) => "backup.run",
        ("DELETE", "/backups/{id}", _) => "backup.delete",
        ("POST", "/backups/{id}/restore", _) => "backup.restore",
        ("POST", "/backup-destinations", _) => "backup_destination.create",
        ("PUT", "/backup-destinations/{id}", _) => "backup_destination.update",
        ("DELETE", "/backup-destinations/{id}", _) => "backup_destination.delete",
        ("POST", "/compose/preview", _) => "compose.preview",
        ("POST", "/compose/import", _) => "compose.import",
        ("POST", "/github/apps/manifest", _) => "github.manifest",
        ("POST", "/github/apps/{id}/install", _) => "github.install",
        ("POST", "/github/apps/{id}/sync", _) => "github.sync",
        ("DELETE", "/github/apps/{id}", _) => "github.app_removed",
        ("POST", "/alert-channels", _) => "alert_channel.create",
        ("PATCH", "/alert-channels/{id}", _) => "alert_channel.update",
        ("DELETE", "/alert-channels/{id}", _) => "alert_channel.delete",
        ("POST", "/alert-channels/{id}/test", _) => "alert_channel.test",
        ("PUT", "/shedding/policy" | "/nodes/{node}/shedding/policy", _) => "shedding.policy_set",
        ("DELETE", "/shedding/policy" | "/nodes/{node}/shedding/policy", _) => {
            "shedding.policy_reset"
        }
        ("POST", "/shedding/release-all" | "/nodes/{node}/shedding/release-all", _) => {
            "shedding.release_all"
        }
        ("POST", "/shedding/pause" | "/nodes/{node}/shedding/pause", _) => "shedding.pause",
        ("POST", "/shedding/resume" | "/nodes/{node}/shedding/resume", _) => "shedding.resume",
        ("POST", "/auth/logout", _) => "auth.logout",
        ("DELETE", "/auth/sessions/{id}", _) => "session.revoke",
        ("POST", "/users", _) => "user.create",
        ("PATCH", "/users/{id}", _) => "user.update",
        ("DELETE", "/users/{id}", _) => "user.delete",
        ("PUT", "/users/me/password", _) => "user.password_change",
        ("POST", "/tokens", _) => "token.create",
        ("DELETE", "/tokens/{id}", _) => "token.delete",
        ("POST", "/nodes/enroll-tokens", _) => "enroll_token.create",
        ("DELETE", "/nodes/enroll-tokens/{id}", _) => "enroll_token.delete",
        ("DELETE", "/nodes/{node}", _) => "node.revoke",
        ("PUT", "/nodes/{node}/tags", _) => "node.tags_set",
        ("POST", "/templates/{id}/instantiate", _) => "template.instantiate",
        ("POST", "/update/check", _) => "update.check",
        ("PUT", "/update/settings", _) => "update.settings_set",
        ("POST", "/update/apply", _) => "update.apply",
        (method, _, _) => return format!("request.{}", method.to_ascii_lowercase()),
    };
    action.to_owned()
}

/// Records every mutating request (`POST`, `PUT`, `PATCH`, `DELETE`) of an
/// authenticated principal with its outcome, including refused ones (`403`).
/// Bodies are never recorded.
pub(super) async fn audit(State(app): State<AppState>, request: Request, next: Next) -> Response {
    if request.method().is_safe() {
        return next.run(request).await;
    }
    let (parts, body) = request.into_parts();
    let actor = parts.extensions.get::<Principal>().map(Principal::actor);
    let action = action_for(
        &parts.method,
        parts
            .extensions
            .get::<MatchedPath>()
            .map_or(parts.uri.path(), MatchedPath::as_str),
    );
    // Inside the nested API router `uri` lacks the `/api/v1` prefix.
    let target = parts
        .extensions
        .get::<OriginalUri>()
        .map_or(&parts.uri, |OriginalUri(uri)| uri)
        .path()
        .to_owned();
    let Client(client) = Client::from_parts(&parts);
    let response = next.run(Request::from_parts(parts, body)).await;
    if let Some(actor) = actor {
        app.record(AuditEvent {
            actor,
            action,
            target,
            ip: client.ip,
            status: Some(response.status().as_u16()),
            details: json!({}),
        })
        .await;
    }
    response
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AuditQuery {
    limit: Option<usize>,
    before: Option<i64>,
}

/// `GET /audit?limit=50&before=<id>`.
pub(super) async fn audit_log(
    State(app): State<AppState>,
    Query(query): Query<AuditQuery>,
) -> ApiResult<Json<Vec<AuditDto>>> {
    let limit = query.limit.unwrap_or(50).clamp(1, 500);
    let entries = app.audit_log(limit, query.before).await?;
    Ok(Json(entries.iter().map(Into::into).collect()))
}

// --- Users ---------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UserBody {
    username: String,
    password: String,
    /// `admin` when absent, as before roles existed.
    role: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct UserPatch {
    role: String,
}

fn parse_role(role: &str) -> Result<Scope, ApiError> {
    role.parse().map_err(|_| {
        AppError::from(ValidationError::new(
            "role",
            role,
            "must be read, deploy or admin",
        ))
        .into()
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct PasswordBody {
    current_password: String,
    new_password: String,
}

/// `GET /users`.
pub(super) async fn list_users(State(app): State<AppState>) -> ApiResult<Json<Vec<UserDto>>> {
    Ok(Json(app.users().await?.iter().map(Into::into).collect()))
}

/// `POST /users`.
pub(super) async fn create_user(
    State(app): State<AppState>,
    Json(body): Json<UserBody>,
) -> ApiResult<(StatusCode, Json<UserDto>)> {
    let role = body.role.as_deref().map_or(Ok(Scope::Admin), parse_role)?;
    let user = app
        .create_user(&body.username, SecretValue::new(body.password), role)
        .await?;
    Ok((StatusCode::CREATED, Json((&user).into())))
}

/// `PATCH /users/{id}`: changes the user's role.
pub(super) async fn update_user(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    Json(body): Json<UserPatch>,
) -> ApiResult<Json<UserDto>> {
    let user = app
        .set_user_role(&principal, parse_id(&id)?, parse_role(&body.role)?)
        .await?;
    Ok(Json((&user).into()))
}

/// `DELETE /users/{id}`.
pub(super) async fn delete_user(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    app.delete_user(&principal, parse_id::<UserId>(&id)?)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /users/me/password`.
pub(super) async fn change_password(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(body): Json<PasswordBody>,
) -> ApiResult<StatusCode> {
    let (user, session) = principal.session()?;
    app.change_password(
        user,
        session.id,
        SecretValue::new(body.current_password),
        SecretValue::new(body.new_password),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- API tokens ----------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TokenBody {
    name: String,
    scopes: Vec<String>,
    ttl_days: Option<u64>,
}

/// `GET /tokens`.
pub(super) async fn list_tokens(State(app): State<AppState>) -> ApiResult<Json<Vec<TokenDto>>> {
    Ok(Json(app.tokens().await?.iter().map(Into::into).collect()))
}

/// `POST /tokens`: the response carries the token itself, shown only once.
pub(super) async fn create_token(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Json(body): Json<TokenBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let scopes = body
        .scopes
        .iter()
        .map(|s| s.parse::<Scope>())
        .collect::<Result<BTreeSet<_>, _>>()
        .map_err(AppError::from)?;
    let ttl = match body.ttl_days {
        None => None,
        Some(days @ 1..=MAX_TTL_DAYS) => Some(Duration::from_hours(days * 24)),
        Some(days) => {
            return Err(AppError::from(ValidationError::new(
                "ttl_days",
                days.to_string(),
                format!("must be 1-{MAX_TTL_DAYS}"),
            ))
            .into());
        }
    };
    // A token created by another token belongs to the same user (if any).
    let user_id = principal.user_id();
    let (token, plaintext) = app
        .create_token(NewToken {
            name: body.name,
            scopes,
            ttl,
            user_id,
        })
        .await?;
    let mut json = serde_json::to_value(TokenDto::from(&token))
        .map_err(|e| AppError::Internal(e.to_string()))?;
    json["token"] = Value::String(plaintext.to_string());
    Ok((StatusCode::CREATED, Json(json)))
}

/// `DELETE /tokens/{id}`.
pub(super) async fn delete_token(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    app.delete_token(parse_id::<ApiTokenId>(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn actions_name_the_resource_and_verb() {
        let svc = "/api/v1/projects/{project}/services/{service}";
        for (method, route, action) in [
            (Method::POST, "/api/v1/projects", "project.create"),
            (
                Method::PATCH,
                "/api/v1/projects/{project}",
                "project.update",
            ),
            (Method::PUT, svc, "service.update"),
            (Method::DELETE, svc, "service.delete"),
            (
                Method::POST,
                &format!("{svc}/deployments"),
                "service.deploy",
            ),
            (Method::PUT, &format!("{svc}/secrets/{{key}}"), "secret.set"),
            (
                Method::PUT,
                "/api/v1/projects/{project}/secrets/{key}",
                "secret.set",
            ),
            (Method::PATCH, "/api/v1/users/{id}", "user.update"),
            (Method::POST, "/api/v1/tokens", "token.create"),
            (Method::PUT, "/api/v1/registries/{host}", "registry.set"),
            (
                Method::DELETE,
                "/api/v1/registries/{host}",
                "registry.delete",
            ),
            (
                Method::POST,
                "/api/v1/nodes/enroll-tokens",
                "enroll_token.create",
            ),
            (Method::DELETE, "/api/v1/nodes/{node}", "node.revoke"),
            (Method::PUT, "/api/v1/nodes/{node}/tags", "node.tags_set"),
            (
                Method::PUT,
                "/api/v1/nodes/{node}/shedding/policy",
                "shedding.policy_set",
            ),
            (
                Method::POST,
                "/api/v1/nodes/{node}/shedding/pause",
                "shedding.pause",
            ),
            (
                Method::POST,
                "/api/v1/templates/{id}/instantiate",
                "template.instantiate",
            ),
            (
                Method::POST,
                &format!("{svc}/backup-policies"),
                "backup_policy.create",
            ),
            (
                Method::POST,
                "/api/v1/backup-policies/{id}/run",
                "backup.run",
            ),
            (
                Method::POST,
                "/api/v1/backups/{id}/restore",
                "backup.restore",
            ),
            (Method::POST, "/api/v1/update/check", "update.check"),
            (
                Method::PUT,
                "/api/v1/update/settings",
                "update.settings_set",
            ),
            (Method::POST, "/api/v1/update/apply", "update.apply"),
            (Method::POST, "/api/v1/auth/logout", "auth.logout"),
            (Method::PATCH, "/api/v1/somewhere", "request.patch"),
        ] {
            assert_eq!(action_for(&method, route), action, "{method} {route}");
        }
    }
}
