//! Fleet endpoints. Payloads are documented in `docs/api.md#nodes`.
//!
//! - `GET /nodes`, `GET /nodes/{node}` (scope `read`): the fleet and one node
//!   with the services placed on it. A node's metrics, health and shedding
//!   live in [`super::monitoring`] and [`super::shedding`].
//!
//! The rest needs the `admin` scope:
//!
//! - `GET /nodes/enroll-tokens`, `POST /nodes/enroll-tokens` (the response
//!   carries the token and the install command, shown only once),
//!   `DELETE /nodes/enroll-tokens/{id}` (withdraws an unused token).
//! - `DELETE /nodes/{node}`: revokes a remote node.
//! - `PUT /nodes/{node}/tags`: replaces a node's tags (tag placements follow).

use std::time::Duration;

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::{Extension, Json};
use serde::Deserialize;
use serde_json::{Value, json};
use zefir_domain::{EnrollTokenId, ValidationError};

use super::dto::{EnrollTokenDto, NodeDetailDto, NodeDto, NodeInfoDto};
use super::{ApiError, ApiResult, AppState};
use crate::app::{AppError, NewEnrollToken, Principal};

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct EnrollTokenBody {
    /// The enrolled node's name; absent lets the agent choose it.
    name: Option<String>,
    /// The enrolled node's tags; absent lets the agent choose them.
    #[serde(default)]
    tags: Vec<String>,
    /// The token's lifetime in seconds (60 to 86 400; default 900).
    ttl_secs: Option<u64>,
}

/// `GET /nodes`: every node, by name.
pub(super) async fn list_nodes(State(app): State<AppState>) -> ApiResult<Json<Vec<NodeInfoDto>>> {
    Ok(Json(app.nodes().await?.iter().map(Into::into).collect()))
}

/// `GET /nodes/{node}`: the node and the services placed on it.
pub(super) async fn get_node(
    State(app): State<AppState>,
    Path(node): Path<String>,
) -> ApiResult<Json<NodeDetailDto>> {
    Ok(Json((&app.node(&node).await?).into()))
}

/// `GET /nodes/enroll-tokens`.
pub(super) async fn list_enroll_tokens(
    State(app): State<AppState>,
) -> ApiResult<Json<Vec<EnrollTokenDto>>> {
    Ok(Json(
        app.enroll_tokens().await?.iter().map(Into::into).collect(),
    ))
}

/// `POST /nodes/enroll-tokens`: the response carries the token and the install
/// command, shown only once.
pub(super) async fn create_enroll_token(
    State(app): State<AppState>,
    Extension(principal): Extension<Principal>,
    body: Option<Json<EnrollTokenBody>>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let body = body.map_or(
        EnrollTokenBody {
            name: None,
            tags: Vec::new(),
            ttl_secs: None,
        },
        |Json(body)| body,
    );
    // A token created by an API token belongs to that token's user (if any).
    let created_by = match &principal {
        Principal::Session { user, .. } => Some(user.id),
        Principal::Token(token) => token.user_id,
    };
    let created = app
        .create_enroll_token(NewEnrollToken {
            node_name: body.name,
            tags: body.tags,
            ttl: body.ttl_secs.map(Duration::from_secs),
            created_by,
        })
        .await?;
    let mut json = serde_json::to_value(EnrollTokenDto::from(&created.token))
        .map_err(|e| AppError::Internal(e.to_string()))?;
    json["token"] = Value::String(created.plaintext.to_string());
    json["ca_sha256"] = Value::String(created.ca_fingerprint.clone());
    json["grpc_url"] = json!(created.grpc_url);
    json["install_command"] = json!(created.install_command());
    json["note"] = json!("the token is shown only once; it enrolls one node before it expires");
    Ok((StatusCode::CREATED, Json(json)))
}

/// `DELETE /nodes/enroll-tokens/{id}`.
pub(super) async fn delete_enroll_token(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    let id: EnrollTokenId = id
        .parse()
        .map_err(|e: ValidationError| ApiError(e.into()))?;
    app.delete_enroll_token(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /nodes/{node}`: revokes the node and returns it.
pub(super) async fn revoke_node(
    State(app): State<AppState>,
    Path(node): Path<String>,
) -> ApiResult<Json<NodeDto>> {
    Ok(Json((&app.revoke_node(&node).await?).into()))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct TagsBody {
    /// The node's new tags (replacing every current one).
    tags: Vec<String>,
}

/// `PUT /nodes/{node}/tags`: replaces the node's tags and returns it.
pub(super) async fn set_node_tags(
    State(app): State<AppState>,
    Path(node): Path<String>,
    Json(body): Json<TagsBody>,
) -> ApiResult<Json<NodeDto>> {
    Ok(Json((&app.set_node_tags(&node, &body.tags).await?).into()))
}
