//! `deploy`, `rollback`, `deployments`, `rollouts` and `releases`.

use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::time::Instant;

use serde_json::{Value, json};

use super::{Ctx, body};
use crate::cli::{DeployArgs, DeploymentsCommand, FollowArgs, RollbackArgs, RolloutsCommand};
use crate::client::decode;
use crate::error::CliError;
use crate::model::{Accepted, Deployment, DeploymentEvent, Release, Rollout, Service};
use crate::output::{Table, or_dash, truncate, write_fields};
use crate::target::{RolloutTarget, ServiceRef};
use crate::time::{fmt_ago, fmt_ago_opt, fmt_clock, fmt_span, now_ms};

/// `zefir deploy <project>/<service> [--image …] [--target …] [--follow]`.
/// Without `--image`, the service's configured image is deployed again.
pub async fn deploy(ctx: &mut Ctx<'_>, args: &DeployArgs) -> Result<(), CliError> {
    let image = if let Some(image) = &args.image {
        image.clone()
    } else {
        let service: Service = decode(&ctx.client.get(&args.target.segments(), &[]).await?)?;
        service.image
    };
    let mut segments = args.target.segments();
    segments.push("deployments");
    let mut request = json!({ "image": image });
    if let Some(targets) = RolloutTarget::to_json(&args.targets) {
        request["targets"] = targets;
    }
    let raw = body(ctx.client.post(&segments, &[], Some(&request)).await?)?;
    let what = format!("{} ({image})", args.target);
    started(ctx, &raw, &what, &args.follow).await
}

/// `zefir rollback <project>/<service> [--release ID] [--target …] [--follow]`.
pub async fn rollback(ctx: &mut Ctx<'_>, args: &RollbackArgs) -> Result<(), CliError> {
    let mut segments = args.target.segments();
    segments.push("rollback");
    // Always send a JSON body: an empty one selects the previous release.
    let mut request = match &args.release {
        Some(id) => json!({ "release_id": id }),
        None => json!({}),
    };
    if let Some(targets) = RolloutTarget::to_json(&args.targets) {
        request["targets"] = targets;
    }
    let raw = body(ctx.client.post(&segments, &[], Some(&request)).await?)?;
    let what = format!("rollback of {}", args.target);
    started(ctx, &raw, &what, &args.follow).await
}

/// Reports an accepted rollout, or follows it.
async fn started(
    ctx: &mut Ctx<'_>,
    raw: &Value,
    what: &str,
    follow: &FollowArgs,
) -> Result<(), CliError> {
    let accepted: Accepted = decode(raw)?;
    // A server older than multi-server answers one deployment, no rollout.
    let Some(rollout) = accepted
        .rollout
        .as_ref()
        .filter(|r| r.deployments.len() > 1)
    else {
        if follow.follow {
            if !ctx.json {
                writeln!(
                    ctx.out,
                    "Deployment {} of {what} is {}.",
                    accepted.deployment_id, accepted.status
                )?;
            }
            return match &accepted.rollout {
                Some(rollout) => self::follow_rollout(ctx, &rollout.id, follow).await,
                None => self::follow(ctx, &accepted.deployment_id, follow).await,
            };
        }
        if ctx.json {
            return ctx.print_json(raw);
        }
        writeln!(
            ctx.out,
            "Deployment {id} of {what} is {status}. Follow it with `zefir deployments show {id}` \
             (or pass --follow next time).",
            id = accepted.deployment_id,
            status = accepted.status,
        )?;
        return Ok(());
    };

    if !ctx.json {
        writeln!(
            ctx.out,
            "Rollout {} of {what} on {} nodes:",
            rollout.id,
            rollout.deployments.len()
        )?;
        let mut table = Table::new(&["NODE", "DEPLOYMENT", "STATUS", "ERROR"]);
        for d in &rollout.deployments {
            table.row(vec![
                or_dash(d.node.as_deref().unwrap_or("")),
                d.deployment_id.clone(),
                d.status.clone(),
                or_dash(d.error.as_deref().unwrap_or("")),
            ]);
        }
        table.write(ctx.out)?;
    }
    if follow.follow {
        return self::follow_rollout(ctx, &rollout.id, follow).await;
    }
    if ctx.json {
        return ctx.print_json(raw);
    }
    writeln!(
        ctx.out,
        "Follow it with `zefir rollouts show {}` (or pass --follow next time).",
        rollout.id
    )?;
    Ok(())
}

/// The node of a rollout's deployment, for messages.
fn node_of(d: &Deployment) -> &str {
    d.node.as_deref().unwrap_or("?")
}

/// What [`follow_rollout`] already printed: events per deployment and the
/// deployments whose outcome was reported.
#[derive(Default)]
struct Progress {
    printed: HashMap<String, usize>,
    reported: HashSet<String>,
}

impl Progress {
    /// Prints the new events of the rollout's unfinished deployments and the
    /// outcome of those that just finished (nothing with `--json`). The
    /// events are read after the rollout, so a finished deployment's last
    /// events come before its outcome.
    async fn update(&mut self, ctx: &mut Ctx<'_>, rollout: &Rollout) -> Result<(), CliError> {
        if ctx.json {
            return Ok(());
        }
        let several = rollout.deployments.len() > 1;
        for d in &rollout.deployments {
            if self.reported.contains(&d.id) {
                continue;
            }
            let events: Vec<DeploymentEvent> = decode(
                &ctx.client
                    .get(&["deployments", &d.id, "events"], &[])
                    .await?,
            )?;
            let seen = self.printed.entry(d.id.clone()).or_default();
            for event in events.iter().skip(*seen) {
                let node = if several {
                    format!("{:<12}  ", node_of(d))
                } else {
                    String::new()
                };
                writeln!(
                    ctx.out,
                    "{}  {node}{:<18}  {}",
                    fmt_clock(event.at),
                    event.status,
                    event.message
                )?;
                write_output(ctx.out, event)?;
            }
            *seen = (*seen).max(events.len());
            if d.is_finished() {
                self.reported.insert(d.id.clone());
                let took = fmt_span(d.finished_at.unwrap_or_else(now_ms) - d.started_at);
                if d.status == "succeeded" {
                    writeln!(
                        ctx.out,
                        "Deployment {} on {} succeeded in {took}.",
                        d.id,
                        node_of(d)
                    )?;
                } else {
                    writeln!(
                        ctx.out,
                        "Deployment {} on {} {} after {took}: {}",
                        d.id,
                        node_of(d),
                        d.status,
                        d.error.as_deref().unwrap_or("no error reported")
                    )?;
                }
            }
        }
        ctx.out.flush()?;
        Ok(())
    }
}

/// The outcome of a finished rollout: `Ok` when it `succeeded`, otherwise
/// [`CliError::Failed`] naming each failed node.
fn outcome(ctx: &mut Ctx<'_>, rollout: &Rollout) -> Result<(), CliError> {
    let took = fmt_span(rollout.finished_at.unwrap_or_else(now_ms) - rollout.started_at);
    let total = rollout.deployments.len();
    if rollout.status == "succeeded" {
        if !ctx.json && total > 1 {
            writeln!(
                ctx.out,
                "Rollout {} succeeded on {total} nodes in {took}.",
                rollout.id
            )?;
        }
        return Ok(());
    }
    let failed: Vec<String> = rollout
        .deployments
        .iter()
        .filter(|d| d.status != "succeeded")
        .map(|d| {
            format!(
                "{}: {}",
                node_of(d),
                d.error.as_deref().unwrap_or("no error reported")
            )
        })
        .collect();
    Err(CliError::Failed(format!(
        "rollout {} {} after {took}: {} of {total} deployments failed ({})",
        rollout.id,
        rollout.status,
        failed.len(),
        failed.join("; ")
    )))
}

/// Polls a rollout until every deployment finished, printing each node's new
/// progress events (prefixed with the node when there are several) and each
/// deployment's outcome. `--json` prints only the final rollout.
///
/// # Errors
///
/// [`CliError::Failed`] unless the rollout `succeeded` (a `partial` or
/// `failed` rollout names its failed nodes), or when `--timeout` elapses.
pub async fn follow_rollout(
    ctx: &mut Ctx<'_>,
    id: &str,
    args: &FollowArgs,
) -> Result<(), CliError> {
    let started = Instant::now();
    let mut progress = Progress::default();
    loop {
        let raw = ctx.client.get(&["rollouts", id], &[]).await?;
        let rollout: Rollout = decode(&raw)?;
        progress.update(ctx, &rollout).await?;
        if rollout.is_finished() {
            if ctx.json {
                ctx.print_json(&raw)?;
            }
            return outcome(ctx, &rollout);
        }
        if let Some(timeout) = args.timeout
            && started.elapsed() >= timeout
        {
            let pending: Vec<String> = rollout
                .deployments
                .iter()
                .filter(|d| !d.is_finished())
                .map(|d| format!("{} {}", node_of(d), d.status))
                .collect();
            return Err(CliError::Failed(format!(
                "gave up after {} with rollout {id} still running ({}); it keeps running on the \
                 server (see `zefir rollouts show {id}`)",
                fmt_span(i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX)),
                pending.join(", ")
            )));
        }
        tokio::time::sleep(args.poll_interval).await;
    }
}

/// Polls a deployment until it finishes, printing its new progress events.
/// `--json` prints only the final deployment.
///
/// # Errors
///
/// [`CliError::Failed`] when the deployment fails (including a rollback after a
/// failed rollout) or `--timeout` elapses.
pub async fn follow(ctx: &mut Ctx<'_>, id: &str, args: &FollowArgs) -> Result<(), CliError> {
    let started = Instant::now();
    let mut printed = 0;
    loop {
        let raw = ctx.client.get(&["deployments", id], &[]).await?;
        let deployment: Deployment = decode(&raw)?;
        let events: Vec<DeploymentEvent> =
            decode(&ctx.client.get(&["deployments", id, "events"], &[]).await?)?;
        if !ctx.json {
            for event in events.iter().skip(printed) {
                writeln!(
                    ctx.out,
                    "{}  {:<18}  {}",
                    fmt_clock(event.at),
                    event.status,
                    event.message
                )?;
                write_output(ctx.out, event)?;
            }
            ctx.out.flush()?;
        }
        printed = printed.max(events.len());

        if deployment.is_finished() {
            if ctx.json {
                ctx.print_json(&raw)?;
            }
            let took =
                fmt_span(deployment.finished_at.unwrap_or_else(now_ms) - deployment.started_at);
            if deployment.status == "succeeded" {
                if !ctx.json {
                    writeln!(ctx.out, "Deployment {id} succeeded in {took}.")?;
                }
                return Ok(());
            }
            return Err(CliError::Failed(format!(
                "deployment {id} {} after {took}: {}",
                deployment.status,
                deployment.error.as_deref().unwrap_or("no error reported")
            )));
        }
        if let Some(timeout) = args.timeout
            && started.elapsed() >= timeout
        {
            return Err(CliError::Failed(format!(
                "gave up after {} with deployment {id} still {}; it keeps running on the server \
                 (see `zefir deployments show {id}`)",
                fmt_span(i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX)),
                deployment.status
            )));
        }
        tokio::time::sleep(args.poll_interval).await;
    }
}

fn duration(d: &Deployment, now: i64) -> String {
    fmt_span(d.finished_at.unwrap_or(now) - d.started_at)
}

/// `zefir deployments …`.
pub async fn deployments(ctx: &mut Ctx<'_>, command: DeploymentsCommand) -> Result<(), CliError> {
    match command {
        DeploymentsCommand::List { target, limit } => list(ctx, target.as_ref(), limit).await,
        DeploymentsCommand::Show { id } => show(ctx, &id).await,
    }
}

async fn list(ctx: &mut Ctx<'_>, target: Option<&ServiceRef>, limit: u32) -> Result<(), CliError> {
    let query = [("limit", limit.to_string())];
    let raw = match target {
        Some(target) => {
            let mut segments = target.segments();
            segments.push("deployments");
            ctx.client.get(&segments, &query).await?
        }
        None => ctx.client.get(&["deployments"], &query).await?,
    };
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let deployments: Vec<Deployment> = decode(&raw)?;
    if deployments.is_empty() {
        writeln!(ctx.out, "No deployments.")?;
        return Ok(());
    }
    let now = now_ms();
    let mut table = Table::new(&[
        "ID", "SERVICE", "STATUS", "TRIGGER", "STARTED", "DURATION", "ERROR",
    ]);
    for d in &deployments {
        let service = match (target, &d.service) {
            (Some(target), _) => target.to_string(),
            (None, Some(service)) => service.label(),
            (None, None) => "-".to_owned(),
        };
        table.row(vec![
            d.id.clone(),
            service,
            d.status.clone(),
            d.trigger.clone(),
            fmt_ago(d.started_at, now),
            duration(d, now),
            truncate(&or_dash(d.error.as_deref().unwrap_or("")), 60),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

/// `zefir deployments show <id>`. `--json` prints
/// `{"deployment": …, "events": […]}`.
async fn show(ctx: &mut Ctx<'_>, id: &str) -> Result<(), CliError> {
    let raw = ctx.client.get(&["deployments", id], &[]).await?;
    let raw_events = ctx.client.get(&["deployments", id, "events"], &[]).await?;
    if ctx.json {
        return ctx.print_json(&json!({ "deployment": raw, "events": raw_events }));
    }
    let d: Deployment = decode(&raw)?;
    let events: Vec<DeploymentEvent> = decode(&raw_events)?;
    let now = now_ms();
    write_fields(
        ctx.out,
        &[
            ("Deployment", d.id.clone()),
            ("Status", d.status.clone()),
            ("Trigger", d.trigger.clone()),
            ("Image", or_dash(d.image.as_deref().unwrap_or(""))),
            ("Release", d.release_id.clone()),
            ("Started", fmt_ago(d.started_at, now)),
            ("Finished", fmt_ago_opt(d.finished_at, now)),
            ("Duration", duration(&d, now)),
            ("Error", or_dash(d.error.as_deref().unwrap_or(""))),
        ],
    )?;
    if !events.is_empty() {
        writeln!(ctx.out)?;
        let mut table = Table::new(&["TIME (UTC)", "STATUS", "MESSAGE"]);
        for e in &events {
            table.row(vec![fmt_clock(e.at), e.status.clone(), e.message.clone()]);
        }
        table.write(ctx.out)?;
        for e in events.iter().filter(|e| e.output.is_some()) {
            writeln!(ctx.out, "\nOutput ({}, {}):", e.status, fmt_clock(e.at))?;
            write_output(ctx.out, e)?;
        }
    }
    Ok(())
}

/// Prints the captured container output of an event, if any, indented under it.
fn write_output(out: &mut dyn Write, event: &DeploymentEvent) -> std::io::Result<()> {
    for line in event.output.as_deref().unwrap_or_default().lines() {
        writeln!(out, "    | {line}")?;
    }
    Ok(())
}

/// `zefir rollouts show <id>`.
pub async fn rollouts(ctx: &mut Ctx<'_>, command: RolloutsCommand) -> Result<(), CliError> {
    let RolloutsCommand::Show { id } = command;
    let raw = ctx.client.get(&["rollouts", &id], &[]).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let rollout: Rollout = decode(&raw)?;
    let now = now_ms();
    write_fields(
        ctx.out,
        &[
            ("Rollout", rollout.id.clone()),
            ("Service", rollout.service.label()),
            ("Status", rollout.status.clone()),
            ("Trigger", rollout.trigger.clone()),
            ("Image", rollout.image.clone()),
            ("Release", rollout.release_id.clone()),
            ("Started", fmt_ago(rollout.started_at, now)),
            ("Finished", fmt_ago_opt(rollout.finished_at, now)),
        ],
    )?;
    if !rollout.deployments.is_empty() {
        writeln!(ctx.out)?;
        let mut table = Table::new(&["NODE", "DEPLOYMENT", "STATUS", "DURATION", "ERROR"]);
        for d in &rollout.deployments {
            table.row(vec![
                or_dash(d.node.as_deref().unwrap_or("")),
                d.id.clone(),
                d.status.clone(),
                duration(d, now),
                truncate(&or_dash(d.error.as_deref().unwrap_or("")), 60),
            ]);
        }
        table.write(ctx.out)?;
    }
    Ok(())
}

/// `zefir releases <project>/<service>`.
pub async fn releases(ctx: &mut Ctx<'_>, target: &ServiceRef) -> Result<(), CliError> {
    let mut segments = target.segments();
    segments.push("releases");
    let raw = ctx.client.get(&segments, &[]).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let releases: Vec<Release> = decode(&raw)?;
    if releases.is_empty() {
        writeln!(ctx.out, "No releases.")?;
        return Ok(());
    }
    let now = now_ms();
    let mut table = Table::new(&["ID", "IMAGE", "DIGEST", "CREATED", "DEPLOYED"]);
    for r in &releases {
        table.row(vec![
            r.id.clone(),
            r.image.clone(),
            r.digest
                .as_deref()
                .map_or_else(|| "-".to_owned(), |d| truncate(d, 19)),
            fmt_ago(r.created_at, now),
            fmt_ago_opt(r.deployed_at, now),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}
