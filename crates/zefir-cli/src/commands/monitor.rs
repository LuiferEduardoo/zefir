//! `health`, `metrics` and `alerts`.

use std::collections::BTreeMap;

use super::Ctx;
use super::services::{health_label, node_query};
use crate::cli::{AlertsCommand, HealthArgs, MetricsArgs};
use crate::client::decode;
use crate::error::CliError;
use crate::model::{Alert, Health, MetricSeries};
use crate::output::{Table, fmt_metric, or_dash, truncate, write_fields};
use crate::time::{fmt_ago, fmt_ago_opt, now_ms, parse_since};

/// `zefir health [<project>/<service>] [--node NAME]`.
pub async fn health(ctx: &mut Ctx<'_>, args: &HealthArgs) -> Result<(), CliError> {
    let now = now_ms();
    let node = args.node.as_deref();
    if let Some(target) = &args.target {
        let mut segments = target.segments();
        segments.push("health");
        let raw = ctx.client.get(&segments, &node_query(node)).await?;
        if ctx.json {
            return ctx.print_json(&raw);
        }
        let h: Health = decode(&raw)?;
        let on = node.map(|n| format!(" on {n}")).unwrap_or_default();
        if h.monitored == Some(false) {
            writeln!(
                ctx.out,
                "{target} is not monitored{on} (stopped, shed, deploying, or internal without a \
                 probe)."
            )?;
            return Ok(());
        }
        let mut fields = vec![("Service", target.to_string())];
        if let Some(node) = node {
            fields.push(("Node", node.to_owned()));
        }
        fields.extend([
            ("State", health_label(&h)),
            ("Since", fmt_ago_opt(h.since, now)),
            ("Last check", fmt_ago_opt(h.last_checked, now)),
            ("Last error", or_dash(h.last_error.as_deref().unwrap_or(""))),
            ("Failures", h.consecutive_failures.unwrap_or(0).to_string()),
            ("Restarts", h.restarts.unwrap_or(0).to_string()),
        ]);
        write_fields(ctx.out, &fields)?;
        return Ok(());
    }

    let raw = match node {
        Some(node) => ctx.client.get(&["nodes", node, "health"], &[]).await?,
        None => ctx.client.get(&["health"], &[]).await?,
    };
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let entries: Vec<Health> = decode(&raw)?;
    if entries.is_empty() {
        writeln!(ctx.out, "No monitored services.")?;
        return Ok(());
    }
    let mut table = Table::new(&[
        "SERVICE",
        "STATE",
        "SINCE",
        "LAST CHECK",
        "FAILURES",
        "RESTARTS",
        "LAST ERROR",
    ]);
    for h in &entries {
        table.row(vec![
            h.service
                .as_ref()
                .map_or_else(|| "-".to_owned(), crate::model::ServiceRef::label),
            health_label(h),
            fmt_ago_opt(h.since, now),
            fmt_ago_opt(h.last_checked, now),
            h.consecutive_failures.unwrap_or(0).to_string(),
            h.restarts.unwrap_or(0).to_string(),
            truncate(&or_dash(h.last_error.as_deref().unwrap_or("")), 60),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

/// Per-metric summary of a series: (last, min, mean of averages, max).
#[must_use]
pub fn summarize(series: &MetricSeries) -> BTreeMap<String, (f64, f64, f64, f64)> {
    let mut acc: BTreeMap<String, (f64, f64, f64, f64, u32)> = BTreeMap::new();
    for point in &series.points {
        for (name, a) in &point.values {
            let entry = acc
                .entry(name.clone())
                .or_insert((a.avg, a.min, 0.0, a.max, 0));
            entry.0 = a.avg;
            entry.1 = entry.1.min(a.min);
            entry.2 += a.avg;
            entry.3 = entry.3.max(a.max);
            entry.4 += 1;
        }
    }
    acc.into_iter()
        .map(|(name, (last, min, sum, max, n))| (name, (last, min, sum / f64::from(n), max)))
        .collect()
}

/// `zefir metrics [<project>/<service>] [--since …] [--resolution …] [--node NAME]`.
pub async fn metrics(ctx: &mut Ctx<'_>, args: &MetricsArgs) -> Result<(), CliError> {
    let now = now_ms();
    let mut query = Vec::new();
    if let Some(since) = &args.since {
        let from = parse_since(since, now).map_err(CliError::usage)?;
        query.push(("from", from.to_string()));
        query.push(("to", now.to_string()));
    }
    if let Some(resolution) = &args.resolution {
        query.push(("resolution", resolution.clone()));
    }
    let node = args.node.as_deref();
    let raw = match (&args.target, node) {
        (Some(target), _) => {
            let mut segments = target.segments();
            segments.push("metrics");
            query.extend(node_query(node));
            ctx.client.get(&segments, &query).await?
        }
        (None, Some(node)) => ctx.client.get(&["nodes", node, "metrics"], &query).await?,
        (None, None) => ctx.client.get(&["metrics", "host"], &query).await?,
    };
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let series: MetricSeries = decode(&raw)?;
    let subject = match (&args.target, node) {
        (Some(target), Some(node)) => format!("{target} on {node}"),
        (Some(target), None) => target.to_string(),
        (None, Some(node)) => format!("host {node}"),
        (None, None) => "host".to_owned(),
    };
    let (Some(first), Some(last)) = (series.points.first(), series.points.last()) else {
        writeln!(ctx.out, "No samples for {subject} in this range.")?;
        return Ok(());
    };
    writeln!(
        ctx.out,
        "Metrics of {subject}: {} {} points from {} to {}.",
        series.points.len(),
        series.resolution,
        fmt_ago(first.at, now),
        fmt_ago(last.at, now)
    )?;
    let mut table = Table::new(&["METRIC", "LAST", "MIN", "AVG", "MAX"]);
    for (name, (last, min, avg, max)) in summarize(&series) {
        let values = [last, min, avg, max].map(|v| fmt_metric(&name, v));
        let mut row = vec![name];
        row.extend(values);
        table.row(row);
    }
    table.write(ctx.out)?;
    Ok(())
}

/// `zefir alerts list [--open] [--limit N]`.
pub async fn alerts(ctx: &mut Ctx<'_>, command: AlertsCommand) -> Result<(), CliError> {
    let AlertsCommand::List { open, limit } = command;
    let mut query = vec![("limit", limit.to_string())];
    if open {
        query.push(("open", "true".to_owned()));
    }
    let raw = ctx.client.get(&["alerts"], &query).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let alerts: Vec<Alert> = decode(&raw)?;
    if alerts.is_empty() {
        writeln!(
            ctx.out,
            "{}",
            if open {
                "No open alerts."
            } else {
                "No alerts."
            }
        )?;
        return Ok(());
    }
    let now = now_ms();
    let mut table = Table::new(&[
        "STATUS", "SEVERITY", "KIND", "SUBJECT", "TITLE", "RAISED", "RESOLVED",
    ]);
    for a in &alerts {
        let subject = match (&a.service, &a.node) {
            (Some(service), _) => service.label(),
            (None, Some(node)) => format!("node {node}"),
            (None, None) => "-".to_owned(),
        };
        table.row(vec![
            a.status.clone(),
            a.severity.clone(),
            a.kind.clone(),
            subject,
            truncate(&a.title, 60),
            fmt_ago(a.created_at, now),
            fmt_ago_opt(a.resolved_at, now),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}
