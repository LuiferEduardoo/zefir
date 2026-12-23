//! `builds` and `deploy --from-git`: images built on the server from a
//! service's GitHub source (see `docs/github.md`).

use serde_json::json;

use super::{Ctx, body, deploy};
use crate::cli::{BuildsCommand, DeployArgs};
use crate::client::decode;
use crate::error::CliError;
use crate::model::{Build, BuildEnd};
use crate::output::{Table, or_dash, truncate, write_fields};
use crate::sse::SseEvent;
use crate::target::ServiceRef;
use crate::time::{fmt_ago, fmt_ago_opt, fmt_span, now_ms};

/// Runs a `builds` subcommand.
///
/// # Errors
///
/// API failures; a failed build's log ends with [`CliError::Failed`].
pub async fn run(ctx: &mut Ctx<'_>, command: BuildsCommand) -> Result<(), CliError> {
    match command {
        BuildsCommand::List { target, limit } => list(ctx, target.as_ref(), limit).await,
        BuildsCommand::Show { id } => show(ctx, &id).await,
        BuildsCommand::Logs { id } => logs(ctx, &id).await.map(|_| ()),
    }
}

async fn list(ctx: &mut Ctx<'_>, target: Option<&ServiceRef>, limit: u32) -> Result<(), CliError> {
    let query = [("limit", limit.to_string())];
    let raw = match target {
        Some(target) => {
            let mut segments = target.segments();
            segments.push("builds");
            ctx.client.get(&segments, &query).await?
        }
        None => ctx.client.get(&["builds"], &query).await?,
    };
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let builds: Vec<Build> = decode(&raw)?;
    if builds.is_empty() {
        writeln!(ctx.out, "No builds.")?;
        return Ok(());
    }
    let now = now_ms();
    let mut table = Table::new(&[
        "ID", "STATUS", "COMMIT", "MESSAGE", "AUTHOR", "TRIGGER", "QUEUED",
    ]);
    for b in &builds {
        table.row(vec![
            b.id.clone(),
            b.status.clone(),
            b.commit.short_sha.clone(),
            truncate(b.commit.title(), 48),
            or_dash(b.commit.author.as_deref().unwrap_or("")),
            b.trigger.clone(),
            fmt_ago(b.created_at, now),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

async fn show(ctx: &mut Ctx<'_>, id: &str) -> Result<(), CliError> {
    let raw = ctx.client.get(&["builds", id], &[]).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let b: Build = decode(&raw)?;
    let now = now_ms();
    let took = match (b.started_at, b.finished_at) {
        (Some(start), Some(end)) => fmt_span(end - start),
        _ => "-".to_owned(),
    };
    write_fields(
        ctx.out,
        &[
            ("Build", b.id.clone()),
            ("Status", b.status.clone()),
            ("Commit", format!("{} {}", b.commit.sha, b.commit.title())),
            ("Author", or_dash(b.commit.author.as_deref().unwrap_or(""))),
            ("Branch", b.branch.clone()),
            ("Trigger", b.trigger.clone()),
            (
                "Deploy",
                if b.deploy { "yes" } else { "build only" }.to_owned(),
            ),
            ("Image", or_dash(b.image.as_deref().unwrap_or(""))),
            ("Image id", or_dash(b.image_id.as_deref().unwrap_or(""))),
            ("Rollout", or_dash(b.rollout_id.as_deref().unwrap_or(""))),
            ("Error", or_dash(b.error.as_deref().unwrap_or(""))),
            ("Queued", fmt_ago(b.created_at, now)),
            ("Finished", fmt_ago_opt(b.finished_at, now)),
            ("Took", took),
        ],
    )?;
    Ok(())
}

/// Streams a build's log until the build ends; returns how it ended.
///
/// # Errors
///
/// [`CliError::Failed`] when the build failed or was cancelled, or the
/// stream was cut.
async fn logs(ctx: &mut Ctx<'_>, id: &str) -> Result<BuildEnd, CliError> {
    let segments = ["builds", id, "logs"];
    let url = ctx.client.url(&segments).to_string();
    let response = ctx.client.stream(&segments, &[]).await?;
    let json = ctx.json;
    let mut end = None;
    super::logs::read_events(ctx, response, &url, |ctx, event: &SseEvent| {
        match event.event.as_str() {
            "log" if json => writeln!(ctx.out, "{}", event.data)?,
            "log" => {
                let line: serde_json::Value = serde_json::from_str(&event.data)
                    .map_err(|e| super::logs::bad_event(event, &e))?;
                writeln!(ctx.out, "{}", line["line"].as_str().unwrap_or(""))?;
            }
            "end" => {
                let done: BuildEnd = serde_json::from_str(&event.data)
                    .map_err(|e| super::logs::bad_event(event, &e))?;
                end = Some(done);
                return Ok(Some(Ok(())));
            }
            _ => {}
        }
        Ok(None)
    })
    .await?;
    let end = end.ok_or_else(|| {
        CliError::Failed(format!("the log stream of build {id} ended unexpectedly"))
    })?;
    if end.status != "succeeded" {
        return Err(CliError::Failed(format!(
            "build {id} {}: {}",
            end.status,
            end.error.as_deref().unwrap_or("no error reported")
        )));
    }
    Ok(end)
}

/// `zefir deploy <project>/<service> --from-git [--commit SHA] [--no-deploy]
/// [--follow]`: queues a build of the service's GitHub source; with
/// `--follow`, streams its log, then follows the rollout that deploys it.
pub async fn deploy_from_git(ctx: &mut Ctx<'_>, args: &DeployArgs) -> Result<(), CliError> {
    let mut segments = args.target.segments();
    segments.push("builds");
    let mut request = json!({ "deploy": !args.no_deploy });
    if let Some(commit) = &args.commit {
        request["commit"] = json!(commit);
    }
    let raw = body(ctx.client.post(&segments, &[], Some(&request)).await?)?;
    let build: Build = decode(&raw)?;
    if !args.follow.follow {
        if ctx.json {
            return ctx.print_json(&raw);
        }
        writeln!(
            ctx.out,
            "Build {id} of {target} ({sha} {title}) is {status}. Follow it with `zefir builds \
             logs {id}` (or pass --follow next time).",
            id = build.id,
            target = args.target,
            sha = build.commit.short_sha,
            title = build.commit.title(),
            status = build.status,
        )?;
        return Ok(());
    }
    if !ctx.json {
        writeln!(
            ctx.out,
            "Build {} of {} ({} {}):",
            build.id,
            args.target,
            build.commit.short_sha,
            build.commit.title()
        )?;
    }
    let end = logs(ctx, &build.id).await?;
    let Some(rollout) = end.rollout_id else {
        if args.no_deploy {
            return Ok(());
        }
        // Built, but its deployment could not be queued.
        let reason = decode::<Build>(&ctx.client.get(&["builds", &build.id], &[]).await?)?
            .error
            .unwrap_or_else(|| "no deployment was queued".to_owned());
        return Err(CliError::Failed(format!("build {}: {reason}", build.id)));
    };
    if !ctx.json {
        writeln!(ctx.out, "Rollout {rollout}:")?;
    }
    deploy::follow_rollout(ctx, &rollout, &args.follow).await
}
