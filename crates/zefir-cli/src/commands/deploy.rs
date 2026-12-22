//! `deploy`, `rollback`, `deployments` and `releases`.

use std::time::Instant;

use serde_json::{Value, json};

use super::{Ctx, body};
use crate::cli::{DeployArgs, DeploymentsCommand, FollowArgs, RollbackArgs};
use crate::client::decode;
use crate::error::CliError;
use crate::model::{Accepted, Deployment, DeploymentEvent, Release, Service};
use crate::output::{Table, or_dash, truncate, write_fields};
use crate::target::ServiceRef;
use crate::time::{fmt_ago, fmt_ago_opt, fmt_clock, fmt_span, now_ms};

/// `zefir deploy <project>/<service> [--image …] [--follow]`. Without
/// `--image`, the service's configured image is deployed again.
pub async fn deploy(ctx: &mut Ctx<'_>, args: &DeployArgs) -> Result<(), CliError> {
    let image = if let Some(image) = &args.image {
        image.clone()
    } else {
        let service: Service = decode(&ctx.client.get(&args.target.segments(), &[]).await?)?;
        service.image
    };
    let mut segments = args.target.segments();
    segments.push("deployments");
    let raw = body(
        ctx.client
            .post(&segments, Some(&json!({ "image": image })))
            .await?,
    )?;
    let what = format!("{} ({image})", args.target);
    started(ctx, &raw, &what, &args.follow).await
}

/// `zefir rollback <project>/<service> [--release ID] [--follow]`.
pub async fn rollback(ctx: &mut Ctx<'_>, args: &RollbackArgs) -> Result<(), CliError> {
    let mut segments = args.target.segments();
    segments.push("rollback");
    // Always send a JSON body: an empty one selects the previous release.
    let request = match &args.release {
        Some(id) => json!({ "release_id": id }),
        None => json!({}),
    };
    let raw = body(ctx.client.post(&segments, Some(&request)).await?)?;
    let what = format!("rollback of {}", args.target);
    started(ctx, &raw, &what, &args.follow).await
}

/// Reports an accepted deployment, or follows it.
async fn started(
    ctx: &mut Ctx<'_>,
    raw: &Value,
    what: &str,
    follow: &FollowArgs,
) -> Result<(), CliError> {
    let accepted: Accepted = decode(raw)?;
    if follow.follow {
        if !ctx.json {
            writeln!(
                ctx.out,
                "Deployment {} of {what} is {}.",
                accepted.deployment_id, accepted.status
            )?;
        }
        return self::follow(ctx, &accepted.deployment_id, follow).await;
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
    Ok(())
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
