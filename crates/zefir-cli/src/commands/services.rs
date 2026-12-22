//! `projects`, `ps` / `services list`, `services show`, `start`, `stop` and
//! `restart`.

use std::collections::HashMap;

use serde_json::Value;

use super::Ctx;
use crate::cli::{PsArgs, ServicesCommand};
use crate::client::{ApiError, decode};
use crate::error::CliError;
use crate::model::{Health, Project, Service};
use crate::output::{Table, or_dash, write_fields};
use crate::target::ServiceRef;
use crate::time::{fmt_ago, now_ms};

/// Turns `503` (no agent attached, monitoring disabled) into `None`, so
/// listings still work without health data.
pub(super) fn optional<T>(result: Result<T, ApiError>) -> Result<Option<T>, ApiError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(err) if err.status() == Some(503) => Ok(None),
        Err(err) => Err(err),
    }
}

/// A health state for tables: `healthy`, `unhealthy (crash loop)`…
pub(super) fn health_label(health: &Health) -> String {
    if health.crash_looping {
        format!("{} (crash loop)", health.state)
    } else {
        health.state.clone()
    }
}

/// `running`, `stopped` or `shed`.
fn state_label(service: &Service) -> String {
    if service.shed {
        "shed".to_owned()
    } else {
        service.desired_state.clone()
    }
}

/// `zefir projects`.
pub async fn projects(ctx: &mut Ctx<'_>) -> Result<(), CliError> {
    let raw = ctx.client.get(&["projects"], &[]).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let projects: Vec<Project> = decode(&raw)?;
    if projects.is_empty() {
        writeln!(ctx.out, "No projects.")?;
        return Ok(());
    }
    let now = now_ms();
    let mut table = Table::new(&["NAME", "INTERNAL NETWORK", "CREATED"]);
    for p in &projects {
        table.row(vec![
            p.name.clone(),
            if p.internal_network { "yes" } else { "no" }.to_owned(),
            fmt_ago(p.created_at, now),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

/// `zefir services …`.
pub async fn run(ctx: &mut Ctx<'_>, command: ServicesCommand) -> Result<(), CliError> {
    match command {
        ServicesCommand::List(args) => list(ctx, &args).await,
        ServicesCommand::Show(args) => show(ctx, &args.target).await,
    }
}

/// `zefir ps [project]`: every service of every project (or of one), with its
/// health. `--json` prints the services with an added `project` field.
pub async fn list(ctx: &mut Ctx<'_>, args: &PsArgs) -> Result<(), CliError> {
    let projects = if let Some(project) = &args.project {
        vec![project.clone()]
    } else {
        let projects: Vec<Project> = decode(&ctx.client.get(&["projects"], &[]).await?)?;
        projects.into_iter().map(|p| p.name).collect()
    };
    let mut raw = Vec::new();
    for project in &projects {
        let services = ctx
            .client
            .get(&["projects", project, "services"], &[])
            .await?;
        for mut service in services.as_array().cloned().unwrap_or_default() {
            if let Value::Object(fields) = &mut service {
                fields.insert("project".to_owned(), Value::String(project.clone()));
            }
            raw.push(service);
        }
    }
    if ctx.json {
        return ctx.print_json(&Value::Array(raw));
    }

    let health: HashMap<String, Health> = match optional(ctx.client.get(&["health"], &[]).await)? {
        Some(raw) => decode::<Vec<Health>>(&raw)?
            .into_iter()
            .filter_map(|h| h.service.clone().map(|s| (s.id, h)))
            .collect(),
        None => HashMap::new(),
    };
    if raw.is_empty() {
        writeln!(ctx.out, "No services.")?;
        return Ok(());
    }
    let now = now_ms();
    let mut table = Table::new(&[
        "SERVICE", "STATE", "HEALTH", "TIER", "IMAGE", "PORT", "DOMAINS", "UPDATED",
    ]);
    for value in &raw {
        let service: Service = decode(value)?;
        let project = value.get("project").and_then(Value::as_str).unwrap_or("");
        table.row(vec![
            format!("{project}/{}", service.name),
            state_label(&service),
            health
                .get(&service.id)
                .map_or_else(|| "-".to_owned(), health_label),
            service.tier.clone(),
            service.image.clone(),
            service
                .port
                .map_or_else(|| "-".to_owned(), |p| p.to_string()),
            or_dash(&service.domains.join(",")),
            fmt_ago(service.updated_at, now),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

/// `zefir services show <project>/<service>`.
pub async fn show(ctx: &mut Ctx<'_>, target: &ServiceRef) -> Result<(), CliError> {
    let raw = ctx.client.get(&target.segments(), &[]).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let service: Service = decode(&raw)?;
    let mut segments = target.segments();
    segments.push("health");
    let health = match optional(ctx.client.get(&segments, &[]).await)? {
        Some(raw) => Some(decode::<Health>(&raw)?),
        None => None,
    };
    let now = now_ms();
    let probe = service.probe.as_ref().map_or_else(
        || "-".to_owned(),
        |p| {
            let what = match (&p.path, p.port) {
                (Some(path), Some(port)) => format!("{} {path} on port {port}", p.kind),
                (Some(path), None) => format!("{} {path}", p.kind),
                (None, Some(port)) => format!("{} on port {port}", p.kind),
                (None, None) => p.kind.clone(),
            };
            format!(
                "{what}, every {}ms (timeout {}ms, {} successes)",
                p.interval_ms, p.timeout_ms, p.healthy_threshold
            )
        },
    );
    let health = match health {
        Some(h) if h.monitored != Some(false) => {
            let mut text = health_label(&h);
            if let Some(since) = h.since {
                text = format!("{text} since {}", fmt_ago(since, now));
            }
            if let Some(error) = h.last_error.filter(|_| h.state == "unhealthy") {
                text = format!("{text}: {error}");
            }
            text
        }
        Some(_) => "not monitored".to_owned(),
        None => "-".to_owned(),
    };
    write_fields(
        ctx.out,
        &[
            ("Service", target.to_string()),
            ("Id", service.id.clone()),
            ("Image", service.image.clone()),
            ("State", state_label(&service)),
            ("Health", health),
            ("Tier", service.tier.clone()),
            (
                "Port",
                service
                    .port
                    .map_or_else(|| "internal".to_owned(), |p| p.to_string()),
            ),
            ("Domains", or_dash(&service.domains.join(", "))),
            ("Env", or_dash(&service.env.join(", "))),
            ("Secrets", or_dash(&service.secrets.join(", "))),
            ("Probe", probe),
            (
                "Migrate",
                service
                    .migrate_cmd
                    .as_ref()
                    .map_or_else(|| "-".to_owned(), |c| c.join(" ")),
            ),
            ("Stop grace", format!("{}s", service.stop_grace_secs)),
            ("Created", fmt_ago(service.created_at, now)),
            ("Updated", fmt_ago(service.updated_at, now)),
        ],
    )?;
    Ok(())
}

/// `zefir start|stop|restart <project>/<service>`.
pub async fn action(ctx: &mut Ctx<'_>, target: &ServiceRef, verb: &str) -> Result<(), CliError> {
    let mut segments = target.segments();
    segments.push(verb);
    let response = ctx.client.post(&segments, None).await?;
    if ctx.json {
        if let Some(raw) = response {
            ctx.print_json(&raw)?;
        }
        return Ok(());
    }
    let done = match verb {
        "start" => "Started",
        "stop" => "Stopped",
        _ => "Restarted",
    };
    writeln!(ctx.out, "{done} {target}.")?;
    Ok(())
}
