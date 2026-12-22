//! Priority Shedding endpoints: status, policy and operator actions, of the
//! default node (`/shedding/…`) or of one node (`/nodes/{node}/shedding/…`).
//! Payloads are documented in `docs/api.md`.

use axum::Json;
use axum::extract::{Path, State};
use serde_json::{Value, json};
use zefir_agent::shedding::ShedStatus;
use zefir_domain::Timestamp;
use zefir_domain::shedding::ShedEntry;

use super::monitoring::service_json;
use super::{ApiResult, AppState};
use crate::app::ShedPolicyInput;

fn entry_json(e: &ShedEntry) -> Value {
    let mut v = service_json(&e.service);
    v["tier"] = json!(e.tier.as_str());
    v["since"] = json!(e.since.as_millis());
    v
}

/// `GET /shedding/status`.
#[must_use]
pub fn status_json(status: &ShedStatus) -> Value {
    let s = &status.state;
    json!({
        "enabled": status.policy.enabled,
        "paused": s.paused,
        "phase": s.phase.as_str(),
        "since": s.since.as_millis(),
        "last_transition_at": s.last_transition.map(Timestamp::as_millis),
        "last_action": s.last_action.as_ref().map(|a| json!({
            "kind": a.kind.as_str(),
            "at": a.at.as_millis(),
            "services": a.services.iter().map(service_json).collect::<Vec<_>>(),
        })),
        "shed": s.shed.iter().map(entry_json).collect::<Vec<_>>(),
        "pinned": s.pinned.iter().map(ToString::to_string).collect::<Vec<_>>(),
        "restored": s.restored.iter().map(service_json).collect::<Vec<_>>(),
        "policy_source": status.source.as_str(),
    })
}

/// `GET /shedding/policy`: the policy in use and where it comes from.
#[must_use]
pub fn policy_json(status: &ShedStatus) -> Value {
    json!({
        "source": status.source.as_str(),
        "policy": ShedPolicyInput::from(status.policy),
    })
}

// Every route exists for the default node (`/shedding/…`, the local node or
// the only node) and for one node (`/nodes/{node}/shedding/…`).

pub(super) async fn status(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(status_json(&app.shedding(None).await?)))
}

pub(super) async fn node_status(
    State(app): State<AppState>,
    Path(node): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(status_json(&app.shedding(Some(&node)).await?)))
}

pub(super) async fn get_policy(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(policy_json(&app.shedding(None).await?)))
}

pub(super) async fn node_get_policy(
    State(app): State<AppState>,
    Path(node): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(policy_json(&app.shedding(Some(&node)).await?)))
}

pub(super) async fn put_policy(
    State(app): State<AppState>,
    Json(input): Json<ShedPolicyInput>,
) -> ApiResult<Json<Value>> {
    Ok(Json(policy_json(&app.set_shed_policy(None, input).await?)))
}

pub(super) async fn node_put_policy(
    State(app): State<AppState>,
    Path(node): Path<String>,
    Json(input): Json<ShedPolicyInput>,
) -> ApiResult<Json<Value>> {
    Ok(Json(policy_json(
        &app.set_shed_policy(Some(&node), input).await?,
    )))
}

pub(super) async fn reset_policy(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(policy_json(&app.reset_shed_policy(None).await?)))
}

pub(super) async fn node_reset_policy(
    State(app): State<AppState>,
    Path(node): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(policy_json(
        &app.reset_shed_policy(Some(&node)).await?,
    )))
}

pub(super) async fn release_all(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(status_json(&app.release_all_shed(None).await?)))
}

pub(super) async fn node_release_all(
    State(app): State<AppState>,
    Path(node): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(status_json(&app.release_all_shed(Some(&node)).await?)))
}

pub(super) async fn pause(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(status_json(&app.pause_shedding(None, true).await?)))
}

pub(super) async fn node_pause(
    State(app): State<AppState>,
    Path(node): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(status_json(
        &app.pause_shedding(Some(&node), true).await?,
    )))
}

pub(super) async fn resume(State(app): State<AppState>) -> ApiResult<Json<Value>> {
    Ok(Json(status_json(&app.pause_shedding(None, false).await?)))
}

pub(super) async fn node_resume(
    State(app): State<AppState>,
    Path(node): Path<String>,
) -> ApiResult<Json<Value>> {
    Ok(Json(status_json(
        &app.pause_shedding(Some(&node), false).await?,
    )))
}
