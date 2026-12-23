//! Undoing a migration (`zefir migrate rollback`, and the executor when a
//! failure leaves no way forward) and finishing one (`zefir migrate
//! finalize`), from its [`Manifest`] and backup directory.
//!
//! A rollback, best effort and in this order: deletes the Zefir services the
//! migration created (their containers and routes; **never volumes**),
//! removes Caddy's fallback route (or, when an earlier migration had already
//! handed ports 80/443 over, routes the domains nginx served before this one
//! to it again), stops Caddy if the migration started it
//! (nginx needs ports 80/443 back), starts the old containers again with
//! their restart policy, writes nginx's original files back, undoes the
//! rebind preparation, and starts or reloads nginx. Every step is reported;
//! a failed step does not stop the others.

use std::path::Path;

use zefir_domain::migration::NginxHost;
use zefir_domain::ports::MigrationProgress;
use zefir_domain::{Hostname, ProjectName, ServiceName};

use super::executor::{Ports, report};
use super::manifest::{HandOver, Manifest, ServiceState};

fn problem(problems: &mut Vec<String>, progress: &dyn MigrationProgress, message: String) {
    report(progress, None, format!("could not {message}"));
    problems.push(message);
}

/// Undoes what `manifest` records; returns what could not be undone. The
/// manifest is updated (and saved) as steps succeed.
pub async fn undo(
    ports: &Ports,
    dir: &Path,
    manifest: &mut Manifest,
    progress: &dyn MigrationProgress,
) -> Vec<String> {
    let mut problems = Vec::new();
    let save = |manifest: &Manifest, problems: &mut Vec<String>| {
        if let Err(e) = manifest.save(ports.backups.as_ref(), dir) {
            problems.push(format!("record the rollback: {e}"));
        }
    };
    delete_services(ports, manifest, progress, &mut problems).await;
    save(manifest, &mut problems);
    release_edge(ports, manifest, progress, &mut problems).await;
    save(manifest, &mut problems);
    start_containers(ports, manifest, progress, &mut problems).await;
    save(manifest, &mut problems);
    restore_nginx(ports, dir, manifest, progress, &mut problems).await;
    manifest.rolled_back = true;
    save(manifest, &mut problems);
    problems
}

/// Deletes the Zefir services the migration created, newest first.
async fn delete_services(
    ports: &Ports,
    manifest: &mut Manifest,
    progress: &dyn MigrationProgress,
    problems: &mut Vec<String>,
) {
    for record in manifest.services.iter_mut().rev().filter(|s| s.created) {
        let name = record.name();
        let ids = (
            ProjectName::new(record.project.as_str()),
            ServiceName::new(record.service.as_str()),
        );
        let (Ok(project), Ok(service)) = ids else {
            problem(problems, progress, format!("delete {name}: invalid name"));
            continue;
        };
        match ports.api.delete_service(&project, &service).await {
            Ok(()) => {
                record.created = false;
                report(
                    progress,
                    Some(&name),
                    "deleted the Zefir service (its volumes stay)".to_owned(),
                );
            }
            Err(e) => problem(problems, progress, format!("delete {name}: {e}")),
        }
    }
}

/// Removes Caddy's route to nginx (or puts back the one an earlier
/// migration left) and stops Caddy if the migration started it, so nginx
/// gets ports 80/443 back.
async fn release_edge(
    ports: &Ports,
    manifest: &mut Manifest,
    progress: &dyn MigrationProgress,
    problems: &mut Vec<String>,
) {
    if let Some(nginx) = manifest.nginx.as_mut()
        && !nginx.previous_fallback.is_empty()
    {
        // An earlier migration's route: the domains nginx served before this
        // one go back to it (idempotent, so a second rollback does it again).
        let hosts: Result<Vec<Hostname>, _> = nginx
            .previous_fallback
            .iter()
            .map(|h| Hostname::new(h.as_str()))
            .collect();
        let restored = match (hosts, nginx.dial.as_deref()) {
            (Ok(hosts), Some(dial)) => ports.edge.set_fallback(&hosts, dial).await,
            (Err(e), _) => Err(super::ports::StepError::new(e.to_string())),
            (_, None) => Err(super::ports::StepError::new("nginx's address is unknown")),
        };
        match restored {
            Ok(()) => {
                nginx.fallback = false;
                report(
                    progress,
                    None,
                    format!(
                        "Caddy forwards {} to nginx again",
                        nginx.previous_fallback.join(", ")
                    ),
                );
            }
            Err(e) => problem(
                problems,
                progress,
                format!("route the earlier domains to nginx again: {e}"),
            ),
        }
    } else if let Some(nginx) = manifest.nginx.as_mut()
        && nginx.fallback
    {
        match ports.edge.remove_fallback().await {
            Ok(()) => nginx.fallback = false,
            Err(e) => problem(
                problems,
                progress,
                format!("remove Caddy's route to nginx: {e}"),
            ),
        }
    }
    if manifest.edge_started {
        match ports.edge.stop().await {
            Ok(()) => {
                manifest.edge_started = false;
                report(
                    progress,
                    None,
                    "stopped Caddy: ports 80/443 go back to nginx".to_owned(),
                );
            }
            Err(e) => problem(problems, progress, format!("stop Caddy: {e}")),
        }
    }
}

/// Starts the old containers again with their restart policy.
async fn start_containers(
    ports: &Ports,
    manifest: &mut Manifest,
    progress: &dyn MigrationProgress,
    problems: &mut Vec<String>,
) {
    for record in manifest.services.iter_mut().filter(|s| s.stopped) {
        let name = record.name();
        if record.state == ServiceState::Finalized {
            problem(
                problems,
                progress,
                format!(
                    "start `{}`: `zefir migrate finalize` removed it",
                    record.container
                ),
            );
            continue;
        }
        let policy = record.restart_policy.clone().unwrap_or_else(|| "no".into());
        let started = match ports
            .containers
            .set_restart_policy(&record.container, &policy)
            .await
        {
            Ok(()) => ports.containers.start(&record.container).await,
            Err(e) => Err(e),
        };
        match started {
            Ok(()) => {
                record.stopped = false;
                record.state = ServiceState::Restored;
                report(
                    progress,
                    Some(&name),
                    format!("started container `{}` again", record.container),
                );
            }
            Err(e) => problem(
                problems,
                progress,
                format!("start `{}`: {e}", record.container),
            ),
        }
    }
}

/// Writes nginx's original files back, undoes the rebind preparation, and
/// starts or reloads nginx.
async fn restore_nginx(
    ports: &Ports,
    dir: &Path,
    manifest: &mut Manifest,
    progress: &dyn MigrationProgress,
    problems: &mut Vec<String>,
) {
    let Some(record) = manifest.nginx.as_mut() else {
        return;
    };
    let nginx = ports.nginx.locate(&NginxHost::from(&record.location));
    let mut files_ok = true;
    if record.rewritten {
        for file in &record.files {
            let restored = match ports.backups.read(dir, &file.backup) {
                Ok(bytes) => match String::from_utf8(bytes) {
                    Ok(text) => nginx.write(&file.path, &text).await,
                    Err(_) => Err(super::ports::StepError::new("the backup is not UTF-8")),
                },
                Err(e) => Err(e),
            };
            if let Err(e) = restored {
                files_ok = false;
                problem(problems, progress, format!("restore {}: {e}", file.path));
            }
        }
        if files_ok {
            record.rewritten = false;
            report(
                progress,
                None,
                format!("restored {} nginx files", record.files.len()),
            );
        }
    }
    if record.prepared {
        let rebind = super::ports::Rebind {
            listen: record.listen.clone().unwrap_or_default(),
            dial: record.dial.clone().unwrap_or_default(),
            joined: record.joined,
        };
        match nginx.undo_rebind(&rebind).await {
            Ok(()) => record.prepared = false,
            Err(e) => problem(problems, progress, format!("undo the nginx rebind: {e}")),
        }
    }
    if record.stopped {
        match nginx.start(record.restore.as_deref()).await {
            Ok(()) => {
                record.stopped = false;
                report(progress, None, "started nginx again".to_owned());
            }
            Err(e) => problem(problems, progress, format!("start nginx: {e}")),
        }
    } else if files_ok {
        let reloaded = match nginx.test().await {
            Ok(()) => nginx.reload().await,
            Err(e) => Err(e),
        };
        match reloaded {
            Ok(()) => report(progress, None, "reloaded nginx".to_owned()),
            Err(e) => problem(problems, progress, format!("reload nginx: {e}")),
        }
    }
}

/// Removes the old containers of the migrated services (stopped, never their
/// volumes); returns what could not be removed.
pub async fn finalize(
    ports: &Ports,
    dir: &Path,
    manifest: &mut Manifest,
    progress: &dyn MigrationProgress,
) -> Vec<String> {
    let mut problems = Vec::new();
    for record in manifest
        .services
        .iter_mut()
        .filter(|s| s.state == ServiceState::Migrated && s.stopped)
    {
        let name = record.name();
        match ports.containers.remove(&record.container).await {
            Ok(()) => {
                record.state = ServiceState::Finalized;
                report(
                    progress,
                    Some(&name),
                    format!(
                        "removed the old container `{}` (its volumes stay)",
                        record.container
                    ),
                );
            }
            Err(e) => problem(
                &mut problems,
                progress,
                format!("remove `{}`: {e}", record.container),
            ),
        }
    }
    if let Err(e) = manifest.save(ports.backups.as_ref(), dir) {
        problems.push(format!("record the finalization: {e}"));
    }
    problems
}

/// What a rollback will do, one line each.
#[must_use]
pub fn describe(manifest: &Manifest) -> Vec<String> {
    let mut lines = Vec::new();
    for record in manifest.services.iter().filter(|s| s.created) {
        lines.push(format!(
            "delete the Zefir service {} (its volumes stay)",
            record.name()
        ));
    }
    if manifest.edge_started {
        lines.push("stop Caddy (ports 80/443 go back to nginx)".to_owned());
    }
    for record in manifest.services.iter().filter(|s| s.stopped) {
        if record.state == ServiceState::Finalized {
            lines.push(format!(
                "cannot start `{}`: finalize removed it",
                record.container
            ));
        } else {
            lines.push(format!("start container `{}` again", record.container));
        }
    }
    if let Some(nginx) = &manifest.nginx
        && !nginx.previous_fallback.is_empty()
    {
        lines.push(format!(
            "route {} to nginx again, as before this migration",
            nginx.previous_fallback.join(", ")
        ));
    }
    if let Some(nginx) = &manifest.nginx {
        if nginx.rewritten {
            lines.push(format!(
                "restore {} nginx files from the backup",
                nginx.files.len()
            ));
        }
        if nginx.stopped {
            lines.push("start nginx again".to_owned());
        } else if nginx.rewritten || nginx.hand_over == HandOver::Rebind {
            lines.push("reload nginx".to_owned());
        }
    }
    lines
}

/// The old containers `finalize` would remove.
#[must_use]
pub fn removable(manifest: &Manifest) -> Vec<&str> {
    manifest
        .services
        .iter()
        .filter(|s| s.state == ServiceState::Migrated && s.stopped)
        .map(|s| s.container.as_str())
        .collect()
}
