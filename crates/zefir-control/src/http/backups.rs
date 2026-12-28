//! The backup endpoints (`docs/backups.md`).

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{Value, json};
use zefir_domain::backup::{BackupDestination, BackupPolicy, BackupRecord, DatabaseIdent};
use zefir_domain::{EnvKey, Timestamp, ValidationError};

use super::{ApiError, ApiResult, AppState};
use crate::app::{BackupView, DestinationInput, PolicyInput, Principal, RestoreInput};

fn parse_id<T: std::str::FromStr<Err = ValidationError>>(raw: &str) -> Result<T, ApiError> {
    raw.parse().map_err(|e: ValidationError| ApiError(e.into()))
}

/// A backup or restore. `destination_name` is `null` for the node's disk and
/// for a deleted destination.
#[must_use]
pub fn backup_json(
    record: &BackupRecord,
    node: Option<&str>,
    destination_name: Option<&str>,
) -> Value {
    let access = &record.access;
    json!({
        "id": record.id.to_string(),
        "kind": record.kind.as_str(),
        "policy_id": record.policy_id.map(|id| id.to_string()),
        "project": record.project.as_str(),
        "service": record.service.as_str(),
        "service_id": record.service_id.to_string(),
        "node": node,
        "engine": access.engine.as_str(),
        "database": access.database.as_ref().map(DatabaseIdent::as_str),
        "destination": record.destination.to_string(),
        "destination_name": destination_name,
        "key": record.key.as_str(),
        "status": record.status.as_str(),
        "phase": record.phase.map(zefir_domain::backup::JobPhase::as_str),
        "size": record.size,
        "sha256": record.sha256,
        "error": record.error,
        "source_id": record.source_id.map(|id| id.to_string()),
        "requested_by": record.requested_by,
        "restorable": record.is_restorable(),
        "created_at": record.created_at.as_millis(),
        "started_at": record.started_at.map(Timestamp::as_millis),
        "finished_at": record.finished_at.map(Timestamp::as_millis),
        "deleting": record.delete_requested_at.is_some(),
        "delete_error": record.delete_error,
    })
}

fn view_json(view: &BackupView) -> Value {
    backup_json(
        &view.record,
        view.node.as_ref().map(zefir_domain::NodeName::as_str),
        view.destination.as_deref(),
    )
}

/// A destination, without any trace of its secret.
fn destination_json(destination: &BackupDestination) -> Value {
    let location = &destination.location;
    json!({
        "id": destination.id.to_string(),
        "name": destination.name.as_str(),
        "endpoint": location.endpoint,
        "region": location.region,
        "bucket": location.bucket,
        "prefix": location.prefix,
        "access_key_id": location.access_key_id,
        "addressing": location.addressing.as_str(),
        "created_at": destination.created_at.as_millis(),
        "updated_at": destination.updated_at.as_millis(),
    })
}

fn policy_json(policy: &BackupPolicy) -> Value {
    let access = &policy.access;
    json!({
        "id": policy.id.to_string(),
        "service_id": policy.service_id.to_string(),
        "engine": access.engine.as_str(),
        "database": access.database.as_ref().map(DatabaseIdent::as_str),
        "username": access.username.as_str(),
        "password_key": access.password_key.as_str(),
        "destination": policy.destination.to_string(),
        "schedule": policy.schedule.to_string(),
        "keep": policy.keep,
        "next_run_at": policy.next_run_at.map(Timestamp::as_millis),
        "created_at": policy.created_at.as_millis(),
        "updated_at": policy.updated_at.as_millis(),
    })
}

fn requested_by(principal: &Principal) -> Option<String> {
    principal.actor().name
}

// --- Destinations ----------------------------------------------------------------

/// `GET /backup-destinations`.
pub(super) async fn list_destinations(State(app): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(
        app.backup_destinations()
            .await?
            .iter()
            .map(destination_json)
            .collect(),
    ))
}

/// `POST /backup-destinations`.
pub(super) async fn create_destination(
    State(app): State<AppState>,
    Json(input): Json<DestinationInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let destination = app.create_backup_destination(input).await?;
    Ok((StatusCode::CREATED, Json(destination_json(&destination))))
}

/// `PUT /backup-destinations/{id}`.
pub(super) async fn update_destination(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<DestinationInput>,
) -> ApiResult<Json<Value>> {
    let destination = app.update_backup_destination(parse_id(&id)?, input).await?;
    Ok(Json(destination_json(&destination)))
}

/// `DELETE /backup-destinations/{id}`.
pub(super) async fn delete_destination(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    app.delete_backup_destination(parse_id(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

// --- Policies --------------------------------------------------------------------

/// `GET …/backup-policies`.
pub(super) async fn list_policies(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(
        app.backup_policies(&project, &service)
            .await?
            .iter()
            .map(policy_json)
            .collect(),
    ))
}

/// `GET …/backup-suggestion`: every field may be `null`.
pub(super) async fn suggestion(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
) -> ApiResult<Json<Value>> {
    let suggested = app.backup_suggestion(&project, &service).await?;
    Ok(Json(json!({
        "engine": suggested.engine.map(zefir_domain::backup::DatabaseEngine::as_str),
        "database": suggested.database.as_ref().map(DatabaseIdent::as_str),
        "username": suggested.username.as_ref().map(DatabaseIdent::as_str),
        "password_key": suggested.password_key.as_ref().map(EnvKey::as_str),
    })))
}

/// `POST …/backup-policies`.
pub(super) async fn create_policy(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Json(input): Json<PolicyInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let policy = app.create_backup_policy(&project, &service, &input).await?;
    Ok((StatusCode::CREATED, Json(policy_json(&policy))))
}

/// `PUT /backup-policies/{id}`.
pub(super) async fn update_policy(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(input): Json<PolicyInput>,
) -> ApiResult<Json<Value>> {
    let policy = app.update_backup_policy(parse_id(&id)?, &input).await?;
    Ok(Json(policy_json(&policy)))
}

/// `DELETE /backup-policies/{id}`.
pub(super) async fn delete_policy(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    app.delete_backup_policy(parse_id(&id)?).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /backup-policies/{id}/run`: `202` with the backups started, one per
/// node.
pub(super) async fn run_policy(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<Vec<Value>>)> {
    let started = app
        .run_backup_policy(parse_id(&id)?, requested_by(&principal))
        .await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(started.iter().map(view_json).collect()),
    ))
}

// --- Backups ---------------------------------------------------------------------

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ListQuery {
    project: Option<String>,
    service: Option<String>,
    limit: Option<u32>,
}

/// `GET /backups?project=&service=&limit=`.
pub(super) async fn list(
    State(app): State<AppState>,
    Query(query): Query<ListQuery>,
) -> ApiResult<Json<Vec<Value>>> {
    let backups = app
        .backups(
            query.project.as_deref(),
            query.service.as_deref(),
            query.limit,
        )
        .await?;
    Ok(Json(backups.iter().map(view_json).collect()))
}

/// `GET /backups/{id}`.
pub(super) async fn get(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(view_json(&app.backup(parse_id(&id)?).await?)))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct DeleteQuery {
    #[serde(default)]
    forget: bool,
}

/// `DELETE /backups/{id}?forget=`: `204` once deleted, `202` with the backup
/// when its object could not be deleted yet.
pub(super) async fn delete(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<DeleteQuery>,
) -> ApiResult<Response> {
    Ok(
        match app.delete_backup(parse_id(&id)?, query.forget).await? {
            None => StatusCode::NO_CONTENT.into_response(),
            Some(view) => (StatusCode::ACCEPTED, Json(view_json(&view))).into_response(),
        },
    )
}

/// `POST /backups/{id}/restore`: `202` with the restore.
pub(super) async fn restore(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    Path(id): Path<String>,
    Json(input): Json<RestoreInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let restore = app
        .restore_backup(parse_id(&id)?, &input, requested_by(&principal))
        .await?;
    Ok((StatusCode::ACCEPTED, Json(view_json(&restore))))
}
