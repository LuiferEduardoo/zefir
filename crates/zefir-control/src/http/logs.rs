//! `GET /api/v1/projects/{project}/services/{service}/logs`: a service's container
//! output as Server-Sent Events, each line tagged with its node (see
//! `docs/api.md#logs`).

use std::convert::Infallible;
use std::time::Duration;

use axum::extract::{Path, Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::{Stream, StreamExt as _};
use serde::Deserialize;
use serde_json::{Value, json};
use zefir_domain::Timestamp;
use zefir_domain::ports::LogStream;

use super::{ApiResult, AppState};
use crate::app::{AppError, LogsInput, NodeLogLine};

/// The query string: `follow`, `tail`, `since` (Unix milliseconds) and `node`
/// (one node's output; without it, every node's, merged).
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LogsQuery {
    #[serde(default)]
    follow: bool,
    tail: Option<u32>,
    since: Option<i64>,
    node: Option<String>,
}

/// The `data` of a `log` event.
fn log_json(line: &NodeLogLine) -> Value {
    json!({
        "node": line.node.as_str(),
        "stream": match line.line.stream {
            LogStream::Stdout => "stdout",
            LogStream::Stderr => "stderr",
        },
        "line": line.line.message,
        "at": line.line.at.map(Timestamp::as_millis),
    })
}

/// The `end` event: `eof` when the output ended, `error` (with the reason) when
/// reading it failed.
fn end_event(error: Option<&AppError>) -> Event {
    let data = match error {
        None => json!({ "reason": "eof" }),
        // Internal details are logged by the use case; the message is generic.
        Some(err) => json!({ "reason": "error", "error": err.to_string() }),
    };
    Event::default().event("end").data(data.to_string())
}

pub(super) async fn service_logs(
    State(app): State<AppState>,
    Path((project, service)): Path<(String, String)>,
    Query(query): Query<LogsQuery>,
) -> ApiResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let input = LogsInput {
        follow: query.follow,
        tail: query.tail,
        since: query.since,
    };
    let lines = app
        .service_logs(&project, &service, query.node.as_deref(), input)
        .await?;
    // `log` events, then one `end` event; `None` once it was sent.
    let events = futures_util::stream::unfold(Some(lines), |lines| async move {
        let mut lines = lines?;
        let event = match lines.next().await {
            Some(Ok(line)) => {
                let event = Event::default()
                    .event("log")
                    .data(log_json(&line).to_string());
                return Some((Ok(event), Some(lines)));
            }
            Some(Err(err)) => end_event(Some(&err)),
            None => end_event(None),
        };
        Some((Ok(event), None))
    });
    Ok(Sse::new(events).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))))
}
