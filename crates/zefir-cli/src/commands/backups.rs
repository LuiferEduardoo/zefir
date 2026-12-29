//! `backups list|run|restore|delete|policies|destinations`: database backups
//! (`docs/backups.md`). The secret key of a destination is never printed nor
//! taken from the command line, and a restore asks for the name of the service
//! whose database it replaces.

use std::io::{BufRead as _, IsTerminal as _, Read as _};
use std::time::Instant;

use serde_json::{Value, json};

use super::secrets::strip_newline;
use super::{Ctx, body};
use crate::cli::{
    AddDestinationArgs, AddPolicyArgs, BackupFollowArgs, BackupsCommand, DestinationsCommand,
    PoliciesCommand, RestoreArgs,
};
use crate::client::decode;
use crate::error::CliError;
use crate::model::{Backup, BackupDestination, BackupPolicy, BackupSuggestion};
use crate::output::{Table, fmt_bytes, or_dash, truncate};
use crate::target::{SecretScope, ServiceRef};
use crate::time::{fmt_ago, fmt_span, fmt_utc, now_ms};

/// `zefir backups …`.
pub async fn run(ctx: &mut Ctx<'_>, command: BackupsCommand) -> Result<(), CliError> {
    match command {
        BackupsCommand::List { scope, limit } => list(ctx, scope.as_ref(), limit).await,
        BackupsCommand::Run {
            target,
            policy,
            follow,
        } => back_up(ctx, &target, policy, &follow).await,
        BackupsCommand::Restore(args) => restore(ctx, &args).await,
        BackupsCommand::Delete { id, forget } => delete(ctx, &id, forget).await,
        BackupsCommand::Policies(command) => match command {
            PoliciesCommand::List { target } => list_policies(ctx, &target).await,
            PoliciesCommand::Add(args) => add_policy(ctx, &args).await,
            PoliciesCommand::Remove { id } => {
                ctx.client.delete(&["backup-policies", &id]).await?;
                if !ctx.json {
                    writeln!(ctx.out, "Removed policy {id}. Its backups stay.")?;
                }
                Ok(())
            }
        },
        BackupsCommand::Destinations(command) => match command {
            DestinationsCommand::List => list_destinations(ctx).await,
            DestinationsCommand::Add(args) => {
                let secret = read_secret(&args)?;
                add_destination(ctx, &args, &secret).await
            }
            DestinationsCommand::Remove { destination } => {
                let id = find_destination(ctx, &destination).await?;
                ctx.client.delete(&["backup-destinations", &id]).await?;
                if !ctx.json {
                    writeln!(ctx.out, "Removed destination {destination}.")?;
                }
                Ok(())
            }
        },
    }
}

// --- Backups ---------------------------------------------------------------------

/// Where a backup is, for people.
fn place(backup: &Backup) -> String {
    match (&backup.destination_name, backup.destination.as_str()) {
        (Some(name), _) => name.clone(),
        (None, "local") => format!(
            "disk of {}",
            backup.node.as_deref().unwrap_or("a lost node")
        ),
        (None, _) => "deleted destination".to_owned(),
    }
}

fn state(backup: &Backup) -> String {
    if backup.deleting {
        return "deleting".to_owned();
    }
    match &backup.phase {
        Some(phase) if backup.status == "running" => format!("running ({phase})"),
        _ => backup.status.clone(),
    }
}

async fn list(ctx: &mut Ctx<'_>, scope: Option<&SecretScope>, limit: u32) -> Result<(), CliError> {
    let mut query = vec![("limit", limit.to_string())];
    match scope {
        Some(SecretScope::Project(project)) => query.push(("project", project.clone())),
        Some(SecretScope::Service(service)) => {
            query.push(("project", service.project.clone()));
            query.push(("service", service.service.clone()));
        }
        None => {}
    }
    let raw = ctx.client.get(&["backups"], &query).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let backups: Vec<Backup> = decode(&raw)?;
    if backups.is_empty() {
        writeln!(
            ctx.out,
            "No backups. Add a policy with `zefir backups policies add <project>/<service>`."
        )?;
        return Ok(());
    }
    let now = now_ms();
    let mut table = Table::new(&[
        "ID", "SERVICE", "DATABASE", "KIND", "STATUS", "SIZE", "WHERE", "CREATED", "ERROR",
    ]);
    for b in &backups {
        let error = b.delete_error.as_deref().or(b.error.as_deref());
        table.row(vec![
            b.id.clone(),
            format!("{}/{}", b.project, b.service),
            b.database.clone().unwrap_or_else(|| "(all)".to_owned()),
            b.kind.clone(),
            state(b),
            b.size.map_or_else(|| "-".to_owned(), fmt_size),
            place(b),
            fmt_ago(b.created_at, now),
            truncate(error.unwrap_or(""), 80),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

#[allow(clippy::cast_precision_loss)] // Shown with one decimal.
fn fmt_size(bytes: u64) -> String {
    fmt_bytes(bytes as f64)
}

async fn back_up(
    ctx: &mut Ctx<'_>,
    target: &ServiceRef,
    policy: Option<String>,
    follow: &BackupFollowArgs,
) -> Result<(), CliError> {
    let policy = match policy {
        Some(id) => id,
        None => only_policy(ctx, target).await?,
    };
    let raw = body(
        ctx.client
            .post(&["backup-policies", &policy, "run"], &[], None)
            .await?,
    )?;
    let started: Vec<Backup> = decode(&raw)?;
    if !follow.follow {
        if ctx.json {
            return ctx.print_json(&raw);
        }
        for b in &started {
            writeln!(
                ctx.out,
                "Backup {} of {target} started on {}.",
                b.id,
                b.node.as_deref().unwrap_or("its node")
            )?;
        }
        return Ok(());
    }
    for b in &started {
        wait(ctx, &b.id, "Backup", follow).await?;
    }
    Ok(())
}

/// The policy of a service that has exactly one.
async fn only_policy(ctx: &Ctx<'_>, target: &ServiceRef) -> Result<String, CliError> {
    let policies = policies(ctx, target).await?.1;
    match policies.as_slice() {
        [policy] => Ok(policy.id.clone()),
        [] => Err(CliError::usage(format!(
            "{target} has no backup policy: add one with `zefir backups policies add {target}`"
        ))),
        _ => Err(CliError::usage(format!(
            "{target} has several backup policies: choose one with --policy (see `zefir backups \
             policies list {target}`)"
        ))),
    }
}

/// Follows a job until it ends.
async fn wait(
    ctx: &mut Ctx<'_>,
    id: &str,
    what: &str,
    args: &BackupFollowArgs,
) -> Result<(), CliError> {
    let started = Instant::now();
    let mut shown = String::new();
    loop {
        let raw = ctx.client.get(&["backups", id], &[]).await?;
        let job: Backup = decode(&raw)?;
        let state = state(&job);
        let finished = matches!(job.status.as_str(), "succeeded" | "failed");
        if !ctx.json && !finished && state != shown {
            writeln!(ctx.out, "{what} {id}: {state}")?;
            ctx.out.flush()?;
            shown = state;
        }
        if finished {
            if ctx.json {
                ctx.print_json(&raw)?;
            }
            if job.status == "failed" {
                return Err(CliError::Failed(format!(
                    "{} {id} failed: {}",
                    what.to_lowercase(),
                    job.error.as_deref().unwrap_or("no error reported")
                )));
            }
            if !ctx.json {
                let took = fmt_span(job.finished_at.unwrap_or_else(now_ms) - job.created_at);
                let size = job
                    .size
                    .map(|size| format!(" ({})", fmt_size(size)))
                    .unwrap_or_default();
                writeln!(ctx.out, "{what} {id} succeeded in {took}{size}.")?;
            }
            return Ok(());
        }
        if let Some(timeout) = args.timeout
            && started.elapsed() >= timeout
        {
            return Err(CliError::Failed(format!(
                "gave up waiting: {} {id} keeps running on the server (see `zefir backups list`)",
                what.to_lowercase()
            )));
        }
        tokio::time::sleep(args.poll_interval).await;
    }
}

async fn restore(ctx: &mut Ctx<'_>, args: &RestoreArgs) -> Result<(), CliError> {
    let backup: Backup = decode(&ctx.client.get(&["backups", &args.id], &[]).await?)?;
    let target = args.into.as_ref().map_or_else(
        || format!("{}/{}", backup.project, backup.service),
        ToString::to_string,
    );
    let confirm = match &args.confirm {
        Some(confirm) => confirm.clone(),
        None => ask_target(ctx, &backup, &target, args.no_safety_backup)?,
    };
    if confirm != target {
        return Err(CliError::usage(format!(
            "nothing was restored: the confirmation is not {target:?}"
        )));
    }
    let raw = body(
        ctx.client
            .post(
                &["backups", &args.id, "restore"],
                &[],
                Some(&json!({
                    "target": target,
                    "confirm": confirm,
                    "safety_backup": !args.no_safety_backup,
                })),
            )
            .await?,
    )?;
    let started: Backup = decode(&raw)?;
    if args.follow.follow {
        return wait(ctx, &started.id, "Restore", &args.follow).await;
    }
    if ctx.json {
        return ctx.print_json(&raw);
    }
    writeln!(
        ctx.out,
        "Restore {} into {target} started. See `zefir backups list {target}`.",
        started.id
    )?;
    Ok(())
}

/// Asks for the name of the service whose database is replaced.
fn ask_target(
    ctx: &mut Ctx<'_>,
    backup: &Backup,
    target: &str,
    unsafe_restore: bool,
) -> Result<String, CliError> {
    if !std::io::stdin().is_terminal() {
        return Err(CliError::usage(format!(
            "a restore replaces the database of {target}: repeat its name with --confirm {target}"
        )));
    }
    let what = backup
        .database
        .as_ref()
        .map_or_else(|| "every database".to_owned(), |d| format!("database {d}"));
    writeln!(
        ctx.err,
        "This replaces {what} of {target} with the backup of {}.",
        fmt_utc(backup.created_at)
    )?;
    writeln!(
        ctx.err,
        "{}",
        if unsafe_restore {
            "The current data is NOT backed up first."
        } else {
            "The current data is backed up first; if that fails, nothing is restored."
        }
    )?;
    write!(ctx.err, "Type {target} to go on: ")?;
    ctx.err.flush()?;
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(line.trim().to_owned())
}

async fn delete(ctx: &mut Ctx<'_>, id: &str, forget: bool) -> Result<(), CliError> {
    let pending = ctx
        .client
        .delete_with(&["backups", id], &[("forget", forget.to_string())])
        .await?;
    if ctx.json {
        if let Some(raw) = pending {
            ctx.print_json(&raw)?;
        }
        return Ok(());
    }
    if let Some(raw) = pending {
        let backup: Backup = decode(&raw)?;
        writeln!(
            ctx.out,
            "Backup {id} could not be deleted yet: {}. It is tried again every 15 minutes; \
             --forget removes only its record.",
            backup.delete_error.as_deref().unwrap_or("no reason given")
        )?;
    } else if forget {
        writeln!(ctx.out, "Forgot backup {id}. Its file, if any, stays.")?;
    } else {
        writeln!(ctx.out, "Deleted backup {id}.")?;
    }
    Ok(())
}

// --- Policies --------------------------------------------------------------------

async fn policies(
    ctx: &Ctx<'_>,
    target: &ServiceRef,
) -> Result<(Value, Vec<BackupPolicy>), CliError> {
    let mut segments = target.segments();
    segments.push("backup-policies");
    let raw = ctx.client.get(&segments, &[]).await?;
    let policies = decode(&raw)?;
    Ok((raw, policies))
}

async fn list_policies(ctx: &mut Ctx<'_>, target: &ServiceRef) -> Result<(), CliError> {
    let (raw, policies) = policies(ctx, target).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    if policies.is_empty() {
        writeln!(
            ctx.out,
            "{target} has no backup policy. Add one with `zefir backups policies add {target}`."
        )?;
        return Ok(());
    }
    let destinations = destinations(ctx).await?.1;
    let mut table = Table::new(&[
        "ID",
        "ENGINE",
        "DATABASE",
        "USER",
        "DESTINATION",
        "SCHEDULE (UTC)",
        "KEEP",
        "NEXT RUN",
    ]);
    for p in &policies {
        let destination = destinations
            .iter()
            .find(|d| d.id == p.destination)
            .map_or(&p.destination, |d| &d.name);
        table.row(vec![
            p.id.clone(),
            p.engine.clone(),
            p.database.clone().unwrap_or_else(|| "(all)".to_owned()),
            p.username.clone(),
            destination.clone(),
            p.schedule.clone(),
            p.keep.to_string(),
            p.next_run_at.map_or_else(|| "-".to_owned(), fmt_utc),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

async fn add_policy(ctx: &mut Ctx<'_>, args: &AddPolicyArgs) -> Result<(), CliError> {
    let mut segments = args.target.segments();
    segments.push("backup-suggestion");
    let suggestion: BackupSuggestion = decode(&ctx.client.get(&segments, &[]).await?)?;
    let field = |given: &Option<String>, suggested: Option<String>, flag: &str| {
        given.clone().or(suggested).ok_or_else(|| {
            CliError::usage(format!(
                "cannot tell the {flag} from the image of {}: pass --{flag}",
                args.target
            ))
        })
    };
    // What the image suggests is only good for the engine it suggests.
    let same = args.engine.is_none() || args.engine == suggestion.engine;
    let engine = field(&args.engine, suggestion.engine, "engine")?;
    let database = if args.all_databases {
        None
    } else if engine == "mongodb" && args.database.is_none() {
        suggestion.database.filter(|_| same)
    } else {
        Some(field(
            &args.database,
            suggestion.database.filter(|_| same),
            "database",
        )?)
    };
    let username = field(
        &args.username,
        suggestion.username.filter(|_| same),
        "username",
    )?;
    let password_key = field(
        &args.password_key,
        suggestion.password_key.filter(|_| same),
        "password-key",
    )?;
    let destination = match args.destination.as_str() {
        "local" => "local".to_owned(),
        name => find_destination(ctx, name).await?,
    };
    segments.pop();
    segments.push("backup-policies");
    let raw = body(
        ctx.client
            .post(
                &segments,
                &[],
                Some(&json!({
                    "engine": engine,
                    "database": database,
                    "username": username,
                    "password_key": password_key,
                    "destination": destination,
                    "schedule": args.schedule,
                    "keep": args.keep,
                })),
            )
            .await?,
    )?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let policy: BackupPolicy = decode(&raw)?;
    writeln!(
        ctx.out,
        "Added policy {}: {} {} as {} (password from {}), {} to {}, keeping {}.",
        policy.id,
        policy.engine,
        policy
            .database
            .as_deref()
            .map_or_else(|| "every database".to_owned(), |d| format!("database {d}")),
        policy.username,
        policy.password_key,
        policy.schedule,
        args.destination,
        policy.keep
    )?;
    writeln!(
        ctx.out,
        "Try it now with `zefir backups run {} --policy {} --follow`.",
        args.target, policy.id
    )?;
    Ok(())
}

// --- Destinations ----------------------------------------------------------------

async fn destinations(ctx: &Ctx<'_>) -> Result<(Value, Vec<BackupDestination>), CliError> {
    let raw = ctx.client.get(&["backup-destinations"], &[]).await?;
    let destinations = decode(&raw)?;
    Ok((raw, destinations))
}

/// The id of a destination given by name or id.
async fn find_destination(ctx: &Ctx<'_>, wanted: &str) -> Result<String, CliError> {
    destinations(ctx)
        .await?
        .1
        .into_iter()
        .find(|d| d.name == wanted || d.id == wanted)
        .map(|d| d.id)
        .ok_or_else(|| {
            CliError::usage(format!(
                "there is no backup destination {wanted:?} (see `zefir backups destinations list`)"
            ))
        })
}

async fn list_destinations(ctx: &mut Ctx<'_>) -> Result<(), CliError> {
    let (raw, destinations) = destinations(ctx).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    if destinations.is_empty() {
        writeln!(
            ctx.out,
            "No destinations: backups can only be kept on the node of each database. Add one \
             with `zefir backups destinations add <name>`."
        )?;
        return Ok(());
    }
    let mut table = Table::new(&["ID", "NAME", "ENDPOINT", "REGION", "BUCKET", "PREFIX"]);
    for d in destinations {
        table.row(vec![
            d.id,
            d.name,
            d.endpoint,
            d.region,
            d.bucket,
            or_dash(d.prefix.as_deref().unwrap_or("")),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

/// Reads the secret access key from standard input (when asked, or when it is
/// not a terminal) or prompts for it without echo.
fn read_secret(args: &AddDestinationArgs) -> Result<String, CliError> {
    let secret = if args.secret_stdin || !std::io::stdin().is_terminal() {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        strip_newline(text)
    } else {
        rpassword::prompt_password(format!("Secret access key of {}: ", args.access_key_id))?
    };
    if secret.is_empty() {
        return Err(CliError::usage("the secret access key is empty"));
    }
    Ok(secret)
}

async fn add_destination(
    ctx: &mut Ctx<'_>,
    args: &AddDestinationArgs,
    secret: &str,
) -> Result<(), CliError> {
    let raw = body(
        ctx.client
            .post(
                &["backup-destinations"],
                &[],
                Some(&json!({
                    "name": args.name,
                    "endpoint": args.endpoint,
                    "region": args.region,
                    "bucket": args.bucket,
                    "prefix": args.prefix,
                    "access_key_id": args.access_key_id,
                    "secret_access_key": secret,
                    "addressing": if args.virtual_host { "virtual_host" } else { "path" },
                })),
            )
            .await?,
    )?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let saved: BackupDestination = decode(&raw)?;
    writeln!(
        ctx.out,
        "Added destination {} (bucket {}). Nothing was written to it yet: the first backup will \
         tell whether the credentials work.",
        saved.name, saved.bucket
    )?;
    Ok(())
}
