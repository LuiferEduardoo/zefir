//! `projects [list|rename]`, `ps` / `services list`, `services show`, `start`, `stop` and
//! `restart`.

use std::collections::HashMap;

use serde_json::{Value, json};

use super::Ctx;
use crate::cli::{ProjectsCommand, PsArgs, ServicesCommand};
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

/// [`optional`], also turning `400` "specify a node" (a fleet of several
/// remote nodes and no default node) into `None`.
fn optional_on_fleet<T>(result: Result<T, ApiError>) -> Result<Option<T>, ApiError> {
    match result {
        Err(err) if err.status() == Some(400) => Ok(None),
        other => optional(other),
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

/// `zefir projects [list|rename]`.
pub async fn projects(ctx: &mut Ctx<'_>, command: Option<ProjectsCommand>) -> Result<(), CliError> {
    match command {
        None | Some(ProjectsCommand::List) => list_projects(ctx).await,
        Some(ProjectsCommand::Rename {
            project,
            display_name,
            clear,
        }) => {
            let display_name = if clear { None } else { display_name };
            rename_project(ctx, &project, display_name).await
        }
    }
}

/// `zefir projects rename <project> <display name>|--clear`.
async fn rename_project(
    ctx: &mut Ctx<'_>,
    project: &str,
    display_name: Option<String>,
) -> Result<(), CliError> {
    let response = ctx
        .client
        .patch(
            &["projects", project],
            &json!({ "display_name": display_name }),
        )
        .await?;
    if ctx.json {
        if let Some(raw) = response {
            ctx.print_json(&raw)?;
        }
        return Ok(());
    }
    let saved: Option<Project> = response.as_ref().map(decode).transpose()?;
    match saved.and_then(|p| p.display_name).or(display_name) {
        Some(label) => writeln!(ctx.out, "Project {project} is now shown as \"{label}\".")?,
        None => writeln!(
            ctx.out,
            "Removed the display name of {project}: it is shown by its name again."
        )?,
    }
    Ok(())
}

/// `zefir projects list`.
async fn list_projects(ctx: &mut Ctx<'_>) -> Result<(), CliError> {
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
    let mut table = Table::new(&["NAME", "DISPLAY NAME", "INTERNAL NETWORK", "CREATED"]);
    for p in &projects {
        table.row(vec![
            p.name.clone(),
            or_dash(p.display_name.as_deref().unwrap_or_default()),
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
    let projects: Vec<Project> = if let Some(project) = &args.project {
        vec![decode(&ctx.client.get(&["projects", project], &[]).await?)?]
    } else {
        decode(&ctx.client.get(&["projects"], &[]).await?)?
    };
    let labels: HashMap<String, String> = projects
        .iter()
        .filter_map(|p| Some((p.name.clone(), p.display_name.clone()?)))
        .collect();
    let mut raw = Vec::new();
    for project in projects.iter().map(|p| &p.name) {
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

    // The default node's health: none on a fleet without a default node.
    let health: HashMap<String, Health> =
        match optional_on_fleet(ctx.client.get(&["health"], &[]).await)? {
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
        "SERVICE", "PROJECT", "STATE", "HEALTH", "TIER", "IMAGE", "PORT", "DOMAINS", "UPDATED",
    ]);
    for value in &raw {
        let service: Service = decode(value)?;
        let project = value.get("project").and_then(Value::as_str).unwrap_or("");
        table.row(vec![
            format!("{project}/{}", service.name),
            labels
                .get(project)
                .map_or_else(|| "-".to_owned(), Clone::clone),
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
    // A service on several nodes has one health per node: see `instances`.
    let health = if service.instances.len() > 1 {
        None
    } else {
        let mut segments = target.segments();
        segments.push("health");
        match optional(ctx.client.get(&segments, &[]).await)? {
            Some(raw) => Some(decode::<Health>(&raw)?),
            None => None,
        }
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
        None if service.instances.len() > 1 => "per node, below".to_owned(),
        None => "-".to_owned(),
    };
    write_fields(
        ctx.out,
        &[
            ("Service", target.to_string()),
            ("Id", service.id.clone()),
            ("Image", service.image.clone()),
            ("Source", source_label(&service)),
            ("Last build", last_build_label(&service, now)),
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
            ("Placement", placement_label(&service)),
            ("Env", or_dash(&service.env.join(", "))),
            ("Secrets", or_dash(&service.secrets.join(", "))),
            ("Volumes", volumes_label(&service)),
            ("Deploys", strategy_label(&service)),
            ("Probe", probe),
            ("Command", argv_label(service.command.as_deref())),
            ("Connection", connection_label(&service)),
            ("Migrate", argv_label(service.migrate_cmd.as_deref())),
            ("Stop grace", format!("{}s", service.stop_grace_secs)),
            ("Created", fmt_ago(service.created_at, now)),
            ("Updated", fmt_ago(service.updated_at, now)),
        ],
    )?;
    if !service.instances.is_empty() {
        writeln!(ctx.out)?;
        let mut table = Table::new(&["NODE", "STATE", "HEALTH"]);
        for i in &service.instances {
            table.row(vec![
                i.node.clone(),
                i.state.clone(),
                or_dash(i.health.as_deref().unwrap_or("")),
            ]);
        }
        table.write(ctx.out)?;
    }
    Ok(())
}

/// How clients of the project connect (`-` without connection details).
fn connection_label(service: &Service) -> String {
    service.connection.as_ref().map_or_else(
        || "-".to_owned(),
        |c| match &c.url_secret {
            Some(key) => format!("{} (full URL: project secret {key})", c.url),
            None => c.url.clone(),
        },
    )
}

/// An argument vector joined by spaces (`-` without one).
fn argv_label(argv: Option<&[String]>) -> String {
    argv.map_or_else(|| "-".to_owned(), |argv| argv.join(" "))
}

/// Where a service's image comes from.
fn source_label(service: &Service) -> String {
    match &service.source {
        Some(s) if s.kind == "github" => format!(
            "github {}@{} ({}{})",
            s.repository.as_deref().unwrap_or("?"),
            s.branch.as_deref().unwrap_or("?"),
            s.dockerfile.as_deref().unwrap_or("Dockerfile"),
            if s.auto_deploy == Some(false) {
                ", deploy on push off"
            } else {
                ""
            }
        ),
        _ => "image".to_owned(),
    }
}

/// A service's last build: status, commit and when (`-` without one).
fn last_build_label(service: &Service, now: i64) -> String {
    service.last_build.as_ref().map_or_else(
        || "-".to_owned(),
        |b| {
            format!(
                "{} {} {} ({}, {})",
                b.status,
                b.commit.short_sha,
                b.commit.title(),
                b.commit.author.as_deref().unwrap_or("unknown author"),
                fmt_ago(b.created_at, now)
            )
        },
    )
}

/// A service's placement (`default node` without one).
fn placement_label(service: &Service) -> String {
    service
        .placement
        .clone()
        .unwrap_or_else(|| "default node".to_owned())
}

/// A service's deploy strategy (`blue-green` from servers that predate them).
fn strategy_label(service: &Service) -> String {
    service
        .deploy_strategy
        .clone()
        .unwrap_or_else(|| "blue-green".to_owned())
}

/// A service's volumes in Compose's short syntax, comma-separated.
fn volumes_label(service: &Service) -> String {
    let volumes: Vec<String> = service.volumes.iter().map(ToString::to_string).collect();
    or_dash(&volumes.join(", "))
}

/// `zefir start|stop|restart <project>/<service> [--node NAME]`.
pub async fn action(
    ctx: &mut Ctx<'_>,
    target: &ServiceRef,
    node: Option<&str>,
    verb: &str,
) -> Result<(), CliError> {
    let mut segments = target.segments();
    segments.push(verb);
    let query = node_query(node);
    let response = ctx.client.post(&segments, &query, None).await?;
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
    match node {
        Some(node) => writeln!(ctx.out, "{done} {target} on {node}.")?,
        None => writeln!(ctx.out, "{done} {target}.")?,
    }
    Ok(())
}

/// The `?node=` query of a command's `--node`.
pub(super) fn node_query(node: Option<&str>) -> Vec<(&'static str, String)> {
    node.map(|n| ("node", n.to_owned())).into_iter().collect()
}
