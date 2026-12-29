//! `logs` and `events`: Server-Sent Events streams read with [`SseParser`].

use futures_util::StreamExt as _;
use serde_json::{Value, json};

use super::Ctx;
use crate::cli::{EventsArgs, LogsArgs};
use crate::client::ApiError;
use crate::error::CliError;
use crate::model::{LogEnd, LogLine, Node};
use crate::sse::{SseEvent, SseParser};
use crate::time::{fmt_clock, fmt_utc, now_ms, parse_since};

/// Reads an SSE response, calling `handle` for each event until it returns
/// `Some(result)` or the stream ends (`None`).
pub(super) async fn read_events<F>(
    ctx: &mut Ctx<'_>,
    response: reqwest::Response,
    url: &str,
    mut handle: F,
) -> Result<Option<Result<(), CliError>>, CliError>
where
    F: FnMut(&mut Ctx<'_>, &SseEvent) -> Result<Option<Result<(), CliError>>, CliError>,
{
    let mut parser = SseParser::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| ApiError::Transport {
            url: url.to_owned(),
            message: e.to_string(),
        })?;
        for event in parser.push(&chunk) {
            if let Some(done) = handle(ctx, &event)? {
                ctx.out.flush()?;
                ctx.err.flush()?;
                return Ok(Some(done));
            }
        }
        ctx.out.flush()?;
        ctx.err.flush()?;
    }
    Ok(None)
}

pub(super) fn bad_event(event: &SseEvent, err: &serde_json::Error) -> CliError {
    CliError::from(ApiError::Decode {
        url: "the server".to_owned(),
        message: format!("{} event: {err}", event.event),
    })
}

/// Whether the fleet has more than one node (revoked ones excluded): a
/// merged log stream may then interleave several nodes. A server that cannot
/// list nodes (older, or an error) counts as one node.
async fn several_nodes(ctx: &Ctx<'_>) -> bool {
    let Ok(raw) = ctx.client.get(&["nodes"], &[]).await else {
        return false;
    };
    serde_json::from_value::<Vec<Node>>(raw)
        .is_ok_and(|nodes| nodes.iter().filter(|n| n.status != "revoked").count() > 1)
}

/// `zefir logs <project>/<service> [--node NAME]`: `stdout` lines go to
/// standard output and `stderr` lines to standard error; on a fleet of several
/// nodes, without `--node`, each line is prefixed with `[<node>]`. `--json`
/// prints every `log` event's data as one JSON line.
pub async fn logs(ctx: &mut Ctx<'_>, args: &LogsArgs) -> Result<(), CliError> {
    let mut query = vec![("follow", args.follow.to_string())];
    if let Some(tail) = args.tail {
        query.push(("tail", tail.to_string()));
    }
    if let Some(since) = &args.since {
        query.push((
            "since",
            parse_since(since, now_ms())
                .map_err(CliError::usage)?
                .to_string(),
        ));
    }
    if let Some(node) = &args.node {
        query.push(("node", node.clone()));
    }
    let tag_nodes = !ctx.json && args.node.is_none() && several_nodes(ctx).await;
    let mut segments = args.target.segments();
    segments.push("logs");
    let url = ctx.client.url(&segments).to_string();
    let response = ctx.client.stream(&segments, &query).await?;
    let json = ctx.json;
    let timestamps = args.timestamps;
    let outcome = read_events(ctx, response, &url, |ctx, event| {
        match event.event.as_str() {
            "log" => {
                if json {
                    writeln!(ctx.out, "{}", event.data)?;
                    return Ok(None);
                }
                let line: LogLine =
                    serde_json::from_str(&event.data).map_err(|e| bad_event(event, &e))?;
                let mut prefix = match (tag_nodes, &line.node) {
                    (true, Some(node)) => format!("[{node}] "),
                    _ => String::new(),
                };
                match (timestamps, line.at) {
                    (true, Some(at)) => {
                        prefix.push_str(&fmt_utc(at));
                        prefix.push(' ');
                    }
                    (true, None) => prefix.push_str("- "),
                    (false, _) => {}
                }
                let sink = if line.stream == "stderr" {
                    &mut *ctx.err
                } else {
                    &mut *ctx.out
                };
                writeln!(sink, "{prefix}{}", line.line)?;
                Ok(None)
            }
            "end" => {
                let end: LogEnd =
                    serde_json::from_str(&event.data).map_err(|e| bad_event(event, &e))?;
                Ok(Some(if end.reason == "error" {
                    Err(CliError::Failed(format!(
                        "the log stream failed: {}",
                        end.error.as_deref().unwrap_or("unknown error")
                    )))
                } else {
                    Ok(())
                }))
            }
            _ => Ok(None),
        }
    })
    .await?;
    outcome.unwrap_or_else(|| {
        Err(CliError::Failed(
            "the log stream ended unexpectedly".to_owned(),
        ))
    })
}

/// The `<project>/<name>` of an event's `service` object.
fn service_label(data: &Value) -> String {
    let service = &data["service"];
    format!(
        "{}/{}",
        service["project"].as_str().unwrap_or("?"),
        service["name"].as_str().unwrap_or("?")
    )
}

fn services_list(data: &Value) -> String {
    data["services"]
        .as_array()
        .map(|services| {
            services
                .iter()
                .map(|s| {
                    format!(
                        "{}/{}",
                        s["project"].as_str().unwrap_or("?"),
                        s["name"].as_str().unwrap_or("?")
                    )
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

fn text(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "-".to_owned(),
        other => other.to_string(),
    }
}

/// A one-line summary of a live event (see `docs/api.md#live-events-sse`).
#[must_use]
pub fn summarize(event: &str, data: &Value) -> String {
    match event {
        "health_changed" => {
            let mut line = format!(
                "{} {} -> {}",
                service_label(data),
                text(&data["from"]),
                text(&data["to"])
            );
            if let Some(reason) = data["reason"].as_str() {
                line.push_str(": ");
                line.push_str(reason);
            }
            line
        }
        "crash_loop" => format!(
            "{} crashed {} times in {}s",
            service_label(data),
            text(&data["crashes"]),
            text(&data["window_secs"])
        ),
        "crash_loop_recovered" => format!("{} stopped crash-looping", service_label(data)),
        "auto_restarted" => format!(
            "{} restarted automatically (attempt {})",
            service_label(data),
            text(&data["attempt"])
        ),
        "disk_usage" => format!(
            "{} at {:.1}% (threshold {}%){}",
            text(&data["mount"]),
            data["used_percent"].as_f64().unwrap_or(0.0),
            text(&data["threshold"]),
            if data["raised"].as_bool() == Some(true) {
                ""
            } else {
                ", back to normal"
            }
        ),
        "shedding" => {
            if data["active"].as_bool() == Some(true) {
                format!("shedding: stopped {}", services_list(data))
            } else {
                format!("shedding ended: restored {}", services_list(data))
            }
        }
        "alert" => format!(
            "[{}] {}: {}",
            text(&data["severity"]),
            text(&data["status"]),
            text(&data["title"])
        ),
        "backup" => {
            let mut line = format!(
                "{} {}/{}: {}",
                if data["kind"] == "restore" {
                    "restore of"
                } else {
                    "backup of"
                },
                text(&data["project"]),
                text(&data["service"]),
                text(&data["status"])
            );
            if let Some(error) = data["error"].as_str() {
                line.push_str(": ");
                line.push_str(error);
            }
            line
        }
        "node_liveness" => format!("node {} {}", text(&data["node"]), text(&data["status"])),
        "lagged" => format!("missed {} events (client too slow)", text(&data["skipped"])),
        "metrics" => {
            let host = &data["host"];
            format!(
                "host cpu {:.1}%, memory {:.1}%, {} services",
                host["cpu_percent"].as_f64().unwrap_or(0.0),
                host["memory_percent"].as_f64().unwrap_or(0.0),
                data["services"].as_array().map_or(0, Vec::len)
            )
        }
        _ => data.to_string(),
    }
}

/// `zefir events`: live events until the server closes the stream (or
/// Ctrl-C). `--json` prints `{"event", "data"}` per line.
pub async fn events(ctx: &mut Ctx<'_>, args: &EventsArgs) -> Result<(), CliError> {
    let url = ctx.client.url(&["events"]).to_string();
    let response = ctx.client.stream(&["events"], &[]).await?;
    let json = ctx.json;
    let metrics = args.metrics;
    read_events(ctx, response, &url, |ctx, event| {
        if event.event == "metrics" && !metrics {
            return Ok(None);
        }
        let data: Value =
            serde_json::from_str(&event.data).unwrap_or_else(|_| Value::String(event.data.clone()));
        if json {
            writeln!(ctx.out, "{}", json!({ "event": event.event, "data": data }))?;
        } else {
            let at = data["at"].as_i64().unwrap_or_else(now_ms);
            writeln!(
                ctx.out,
                "{}  {:<20}  {}",
                fmt_clock(at),
                event.event,
                summarize(&event.event, &data)
            )?;
        }
        Ok(None)
    })
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summarizes_live_events() {
        let svc = json!({ "id": "1", "project": "shop", "name": "api" });
        assert_eq!(
            summarize(
                "health_changed",
                &json!({ "service": svc, "from": "healthy", "to": "unhealthy", "reason": "HTTP 500" })
            ),
            "shop/api healthy -> unhealthy: HTTP 500"
        );
        assert_eq!(
            summarize("shedding", &json!({ "active": true, "services": [svc] })),
            "shedding: stopped shop/api"
        );
        assert_eq!(
            summarize(
                "alert",
                &json!({ "severity": "critical", "status": "firing", "title": "Service shop/api is down" })
            ),
            "[critical] firing: Service shop/api is down"
        );
        assert_eq!(
            summarize(
                "disk_usage",
                &json!({ "mount": "/", "used_percent": 91.26, "threshold": 90, "raised": true })
            ),
            "/ at 91.3% (threshold 90%)"
        );
        assert_eq!(
            summarize(
                "backup",
                &json!({ "kind": "restore", "project": "shop", "service": "db",
                         "status": "failed", "error": "no space left" })
            ),
            "restore of shop/db: failed: no space left"
        );
        assert_eq!(summarize("unknown", &json!({ "a": 1 })), "{\"a\":1}");
    }
}
