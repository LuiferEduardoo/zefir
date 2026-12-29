//! Monitoring endpoints: metrics and health (of the default node, of a node
//! with `?node=` or `/nodes/{node}/…`, of a service), alerts, alert channels and
//! the live event stream (Server-Sent Events). Payloads are documented in
//! `docs/api.md`.

use std::convert::Infallible;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::Stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::RecvError;
use zefir_agent::monitor::{MetricsSnapshot, ServiceHealth};
use zefir_domain::monitor::{MetricSeries, MonitorEvent, ServiceRef};
use zefir_domain::ports::AlertQuery;
use zefir_domain::{AlertChannel, AlertRecord, Timestamp};

use super::{ApiResult, AppState};
use crate::app::{AppError, RangeInput};
use crate::monitoring::{ChannelInput, ChannelPatch, LiveEvent};

// --- JSON shapes ---------------------------------------------------------------

/// `{"id", "project", "name"}`.
#[must_use]
pub fn service_json(s: &ServiceRef) -> Value {
    json!({ "id": s.id.to_string(), "project": s.project.as_str(), "name": s.name.as_str() })
}

/// A metric series: `{"subject", "resolution", "points": [{"at", "values":
/// {"<metric>": {"avg", "min", "max", "samples"}}}]}`.
#[must_use]
pub fn series_json(series: &MetricSeries) -> Value {
    let points: Vec<Value> = series
        .points
        .iter()
        .map(|p| {
            let values: serde_json::Map<String, Value> = p
                .values
                .iter()
                .map(|(k, a)| {
                    (
                        k.clone(),
                        json!({ "avg": a.avg, "min": a.min, "max": a.max, "samples": a.samples }),
                    )
                })
                .collect();
            json!({ "at": p.at.as_millis(), "values": values })
        })
        .collect();
    json!({
        "subject": series.subject.to_string(),
        "resolution": series.resolution.as_str(),
        "points": points,
    })
}

/// One service's health.
#[must_use]
pub fn health_json(h: &ServiceHealth) -> Value {
    json!({
        "service": service_json(&h.service),
        "state": h.state.as_str(),
        "since": h.since.as_millis(),
        "last_checked": h.last_checked.map(Timestamp::as_millis),
        "last_error": h.last_error,
        "consecutive_failures": h.consecutive_failures,
        "restarts": h.restarts,
        "crash_looping": h.crash_looping,
    })
}

/// An alert history record.
#[must_use]
pub fn alert_json(r: &AlertRecord) -> Value {
    let a = &r.alert;
    json!({
        "id": r.id.to_string(),
        "kind": a.kind.as_str(),
        "severity": a.severity.as_str(),
        "status": if r.resolved_at.is_some() { "resolved" } else { "firing" },
        "fingerprint": a.fingerprint,
        "node": a.node.as_ref().map(|n| n.as_str().to_owned()),
        "service": a.service.as_ref().map(service_json),
        "title": a.title,
        "message": a.message,
        "created_at": a.at.as_millis(),
        "resolved_at": r.resolved_at.map(Timestamp::as_millis),
        "notified_at": r.notified_at.map(Timestamp::as_millis),
        "suppressed": r.suppressed.map(zefir_domain::Suppression::as_str),
    })
}

/// An alert channel. The configuration (tokens, webhook URLs) is never returned;
/// `target` is a non-secret summary.
#[must_use]
pub fn channel_json(c: &AlertChannel) -> Value {
    json!({
        "id": c.id.to_string(),
        "name": c.name,
        "kind": c.kind.as_str(),
        "enabled": c.enabled,
        "min_severity": c.min_severity.as_str(),
        "target": c.summary,
        "created_at": c.created_at.as_millis(),
        "updated_at": c.updated_at.as_millis(),
    })
}

fn snapshot_json(s: &MetricsSnapshot) -> Value {
    json!({
        "node": s.node.as_str(),
        "at": s.at.as_millis(),
        "host": s.host.as_ref().map(|h| &h.values),
        "services": s.services.iter().map(|(svc, sample)| json!({
            "service": service_json(svc),
            "values": sample.values,
        })).collect::<Vec<_>>(),
    })
}

fn event_json(node: &str, event: &MonitorEvent) -> Value {
    let mut body = match event {
        MonitorEvent::HealthChanged {
            service,
            transition,
        } => json!({
            "service": service_json(service),
            "from": transition.from.as_str(),
            "to": transition.to.as_str(),
            "reason": transition.reason,
        }),
        MonitorEvent::CrashLoopStarted {
            service,
            crashes,
            window,
            ..
        } => json!({
            "service": service_json(service),
            "crashes": crashes,
            "window_secs": window.as_secs(),
        }),
        MonitorEvent::CrashLoopRecovered { service, .. } => {
            json!({ "service": service_json(service) })
        }
        MonitorEvent::DiskUsage {
            mount,
            used_percent,
            threshold,
            raised,
            ..
        } => json!({
            "mount": mount,
            "used_percent": used_percent,
            "threshold": threshold,
            "raised": raised,
        }),
        MonitorEvent::AutoRestarted {
            service,
            attempt,
            error,
            ..
        } => json!({ "service": service_json(service), "attempt": attempt, "error": error }),
        MonitorEvent::Shedding {
            active, services, ..
        } => json!({
            "active": active,
            "services": services.iter().map(service_json).collect::<Vec<_>>(),
        }),
    };
    body["node"] = json!(node);
    body["at"] = json!(event.at().as_millis());
    body
}

/// The SSE event name and JSON data of a live event.
#[must_use]
pub fn live_json(event: &LiveEvent) -> (&'static str, Value) {
    match event {
        LiveEvent::Metrics(snapshot) => ("metrics", snapshot_json(snapshot)),
        LiveEvent::Monitor { node, event } => (event.kind(), event_json(node.as_str(), event)),
        LiveEvent::Alert { record, status } => {
            let mut body = alert_json(record);
            body["status"] = json!(status.as_str());
            ("alert", body)
        }
        LiveEvent::Backup { node, record } => (
            "backup",
            super::backups::backup_json(record, Some(node.as_str()), None),
        ),
        LiveEvent::Liveness { node, lost, at } => (
            "node_liveness",
            json!({
                "node": node.as_str(),
                "status": if *lost { "lost" } else { "online" },
                "at": at.as_millis(),
            }),
        ),
    }
}

// --- Handlers -------------------------------------------------------------------

/// The query of metrics routes: a range and, outside `/nodes/{node}/…`, the
/// node to ask.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RangeQuery {
    from: Option<i64>,
    to: Option<i64>,
    resolution: Option<String>,
    node: Option<String>,
}

impl RangeQuery {
    fn input(&self) -> Result<RangeInput, AppError> {
        Ok(RangeInput {
            from: self.from,
            to: self.to,
            resolution: self.resolution.as_deref().map(str::parse).transpose()?,
        })
    }
}

/// `?node=<name>`: the node a node-level or service read or command targets.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct NodeQuery {
    pub(super) node: Option<String>,
}

/// Refuses `?node=` on a `/nodes/{node}/…` route, which names its node.
fn no_node_query(node: Option<&String>) -> Result<(), AppError> {
    match node {
        Some(_) => Err(AppError::BadRequest(
            "the node is in the path: remove `node` from the query".to_owned(),
        )),
        None => Ok(()),
    }
}

/// `GET /metrics/host[?node=]`: host metrics of a node (the default node
/// without `node`).
pub(super) async fn host_metrics(
    State(app): State<AppState>,
    Query(range): Query<RangeQuery>,
) -> ApiResult<Json<Value>> {
    let series = app
        .host_metrics(range.node.as_deref(), range.input()?)
        .await?;
    Ok(Json(series_json(&series)))
}

/// `GET /nodes/{node}/metrics`: host metrics of the node.
pub(super) async fn node_metrics(
    State(app): State<AppState>,
    Path(node): Path<String>,
    Query(range): Query<RangeQuery>,
) -> ApiResult<Json<Value>> {
    no_node_query(range.node.as_ref())?;
    let series = app.host_metrics(Some(&node), range.input()?).await?;
    Ok(Json(series_json(&series)))
}

/// `GET …/services/{service}/metrics[?node=]`.
pub(super) async fn service_metrics(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Query(range): Query<RangeQuery>,
) -> ApiResult<Json<Value>> {
    let series = app
        .service_metrics(&project, &service, range.node.as_deref(), range.input()?)
        .await?;
    Ok(Json(series_json(&series)))
}

/// `GET /health[?node=]`: the health of every service a node monitors.
pub(super) async fn health(
    State(app): State<AppState>,
    Query(query): Query<NodeQuery>,
) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(
        app.health(query.node.as_deref())
            .await?
            .iter()
            .map(health_json)
            .collect(),
    ))
}

/// `GET /nodes/{node}/health`.
pub(super) async fn node_health(
    State(app): State<AppState>,
    Path(node): Path<String>,
) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(
        app.health(Some(&node))
            .await?
            .iter()
            .map(health_json)
            .collect(),
    ))
}

/// `GET …/services/{service}/health[?node=]`.
pub(super) async fn service_health(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Query(query): Query<NodeQuery>,
) -> ApiResult<Json<Value>> {
    let health = app
        .service_health(&project, &service, query.node.as_deref())
        .await?;
    Ok(Json(match health {
        Some(h) => {
            let mut body = health_json(&h);
            body["monitored"] = json!(true);
            body
        }
        None => json!({ "state": "unknown", "monitored": false }),
    }))
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AlertsQuery {
    limit: Option<usize>,
    before: Option<i64>,
    open: Option<bool>,
}

pub(super) async fn alerts(
    State(app): State<AppState>,
    Query(q): Query<AlertsQuery>,
) -> ApiResult<Json<Vec<Value>>> {
    let records = app
        .monitoring()?
        .alerts(AlertQuery {
            limit: q.limit.unwrap_or(50).clamp(1, 500),
            before: q.before.map(Timestamp::from_millis),
            open_only: q.open.unwrap_or(false),
        })
        .await?;
    Ok(Json(records.iter().map(alert_json).collect()))
}

pub(super) async fn list_channels(State(app): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    let channels = app.monitoring()?.channels().await?;
    Ok(Json(channels.iter().map(channel_json).collect()))
}

pub(super) async fn create_channel(
    State(app): State<AppState>,
    Json(input): Json<ChannelInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let channel = app.monitoring()?.create_channel(input).await?;
    Ok((StatusCode::CREATED, Json(channel_json(&channel))))
}

pub(super) async fn get_channel(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<Json<Value>> {
    let hub = app.monitoring()?;
    let channel = hub
        .channels()
        .await?
        .into_iter()
        .find(|c| c.id.to_string() == id)
        .ok_or_else(|| AppError::NotFound(format!("alert channel `{id}`")))?;
    Ok(Json(channel_json(&channel)))
}

pub(super) async fn update_channel(
    State(app): State<AppState>,
    Path(id): Path<String>,
    Json(patch): Json<ChannelPatch>,
) -> ApiResult<Json<Value>> {
    let channel = app.monitoring()?.update_channel(&id, patch).await?;
    Ok(Json(channel_json(&channel)))
}

pub(super) async fn delete_channel(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    app.monitoring()?.delete_channel(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(super) async fn test_channel(
    State(app): State<AppState>,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    app.monitoring()?.test_channel(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/events`: live events as Server-Sent Events. The stream ends when
/// the server shuts down; a client that falls behind receives a `lagged` event
/// with the number of skipped events.
pub(super) async fn events(
    State(app): State<AppState>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let hub = app.monitoring()?;
    let receiver = hub.subscribe();
    let shutdown = hub.shutdown_token().clone();
    let stream = futures_util::stream::unfold(
        (receiver, shutdown),
        |(mut receiver, shutdown)| async move {
            let event = tokio::select! {
                () = shutdown.cancelled() => return None,
                next = receiver.recv() => match next {
                    Ok(live) => {
                        let (name, data) = live_json(&live);
                        Event::default().event(name).data(data.to_string())
                    }
                    Err(RecvError::Lagged(skipped)) => Event::default()
                        .event("lagged")
                        .data(json!({ "skipped": skipped }).to_string()),
                    Err(RecvError::Closed) => return None,
                },
            };
            Some((Ok(event), (receiver, shutdown)))
        },
    );
    Ok(Sse::new(stream).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}
