//! `update status|check|apply|settings`: the self-update of the Control Plane
//! and its fleet (see `docs/updates.md`). `update apply-staged`, the
//! privileged side, lives in [`crate::updater`].

use std::io::{BufRead as _, IsTerminal as _, Write};

use serde_json::{Value, json};
use zefir_domain::update::{MaintenanceWindow, UpdateMode};

use super::Ctx;
use crate::cli::UpdateCommand;
use crate::error::CliError;
use crate::output::Table;
use crate::time::{fmt_ago, now_ms};

/// `zefir update …` (every subcommand but `apply-staged`).
pub async fn run(ctx: &mut Ctx<'_>, command: UpdateCommand) -> Result<(), CliError> {
    match command {
        UpdateCommand::Status => {
            let status = ctx.client.get(&["update"], &[]).await?;
            show(ctx, &status)
        }
        UpdateCommand::Check => {
            let status = ctx
                .client
                .post(&["update", "check"], &[], None)
                .await?
                .unwrap_or(Value::Null);
            show(ctx, &status)
        }
        UpdateCommand::Apply { yes } => apply(ctx, yes).await,
        UpdateCommand::Settings { mode, window } => settings(ctx, mode, window).await,
        UpdateCommand::ApplyStaged(_) => Err(CliError::usage(
            "`zefir update apply-staged` runs on the server, as root",
        )),
    }
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key].as_str().unwrap_or("-")
}

/// What `status` means, in words.
fn describe(status: &Value) -> String {
    let latest = status["latest"]["version"].as_str().unwrap_or("?");
    match text(status, "status") {
        "available" => format!("update available: {latest}"),
        "major_upgrade" => format!(
            "{latest} is a new major version: follow its release notes and run install.sh on every node"
        ),
        "not_installable" => format!("{latest} has no SHA256SUMS: it cannot be applied"),
        _ => "up to date".to_owned(),
    }
}

fn show(ctx: &mut Ctx<'_>, status: &Value) -> Result<(), CliError> {
    if ctx.json {
        return ctx.print_json(status);
    }
    let now = now_ms();
    let out = &mut *ctx.out;
    writeln!(out, "Current version:  {}", text(status, "current_version"))?;
    writeln!(out, "Status:           {}", describe(status))?;
    if let Some(latest) = status["latest"].as_object() {
        writeln!(
            out,
            "Latest release:   {} ({}, published {})",
            latest["version"].as_str().unwrap_or("?"),
            latest["name"].as_str().unwrap_or(""),
            latest["published_at"].as_str().unwrap_or("?")
        )?;
        if let Some(url) = latest["url"].as_str().filter(|u| !u.is_empty()) {
            writeln!(out, "Release notes:    {url}")?;
        }
    }
    let checked = status["checked_at"]
        .as_i64()
        .map_or_else(|| "never".to_owned(), |at| fmt_ago(at, now));
    if status["check_enabled"].as_bool() == Some(false) {
        writeln!(out, "Checked:          disabled ([updates] check = false)")?;
    } else {
        writeln!(out, "Checked:          {checked}")?;
    }
    if let Some(error) = status["check_error"].as_str() {
        writeln!(out, "Last check error: {error}")?;
    }
    let settings = &status["settings"];
    writeln!(
        out,
        "Mode:             {} (window {}-{} UTC)",
        text(settings, "mode"),
        text(&settings["window"], "start"),
        text(&settings["window"], "end")
    )?;
    if let Some(at) = status["next_window_at"].as_i64() {
        writeln!(out, "Next window:      {}", fmt_ago(at, now))?;
    }
    writeln!(
        out,
        "Updater:          {}",
        if status["updater_installed"].as_bool() == Some(true) {
            "installed"
        } else {
            "not installed on this host (run install.sh once more)"
        }
    )?;
    if let Some(request) = status["request"].as_object() {
        writeln!(
            out,
            "Pending update:   {} (requested {})",
            request["version"].as_str().unwrap_or("?"),
            request["requested_at"]
                .as_i64()
                .map_or_else(|| "-".to_owned(), |at| fmt_ago(at, now))
        )?;
    }
    if let Some(run) = status["last_run"].as_object() {
        write!(
            out,
            "Last update:      {} -> {}: {}",
            run["from"].as_str().unwrap_or("?"),
            run["to"].as_str().unwrap_or("?"),
            run["phase"].as_str().unwrap_or("?")
        )?;
        match run["error"].as_str() {
            Some(error) => writeln!(out, " ({error})")?,
            None => writeln!(out)?,
        }
    }
    if let Some(skipped) = status["skipped_version"].as_str() {
        writeln!(
            out,
            "Skipped:          {skipped} (rolled back; not retried automatically)"
        )?;
    }
    let agents = status["agents"].as_array().cloned().unwrap_or_default();
    if !agents.is_empty() {
        writeln!(out)?;
        let mut table = Table::new(&["NODE", "VERSION", "STATE", "ERROR"]);
        for agent in &agents {
            table.row(vec![
                text(agent, "node").to_owned(),
                text(agent, "version").to_owned(),
                text(agent, "state").replace('_', " "),
                text(agent, "error").to_owned(),
            ]);
        }
        table.write(out)?;
    }
    Ok(())
}

/// Asks `question` on the terminal unless `yes`.
fn confirm(yes: bool, question: &str, out: &mut dyn Write) -> Result<bool, CliError> {
    if yes {
        return Ok(true);
    }
    if !std::io::stdin().is_terminal() {
        return Err(CliError::usage(
            "nothing was changed: pass --yes to confirm without a terminal",
        ));
    }
    write!(out, "{question} [y/N] ")?;
    out.flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

/// Whether some agent lags and can update itself.
fn agents_behind(status: &Value) -> usize {
    status["agents"]
        .as_array()
        .map_or(0, |a| a.iter().filter(|a| a["state"] == "behind").count())
}

async fn apply(ctx: &mut Ctx<'_>, yes: bool) -> Result<(), CliError> {
    let status = ctx.client.get(&["update"], &[]).await?;
    let current = text(&status, "current_version").to_owned();
    let question = if status["available"].as_bool() == Some(true) {
        let to = status["latest"]["version"].as_str().unwrap_or("?");
        format!(
            "Update Zefir from {current} to {to}? Zefir's services restart; your containers keep \
             running, and the nodes follow one at a time."
        )
    } else if agents_behind(&status) > 0 {
        format!(
            "Update {} agent(s) to {current}, one node at a time?",
            agents_behind(&status)
        )
    } else {
        writeln!(
            ctx.out,
            "Zefir {current} is up to date: {}.",
            describe(&status)
        )?;
        return Ok(());
    };
    if !confirm(yes, &question, ctx.out)? {
        writeln!(ctx.out, "Nothing was changed.")?;
        return Ok(());
    }
    let after = ctx
        .client
        .post(&["update", "apply"], &[], None)
        .await?
        .unwrap_or(Value::Null);
    if ctx.json {
        return ctx.print_json(&after);
    }
    match after["request"]["version"].as_str() {
        Some(version) => writeln!(
            ctx.out,
            "Update to {version} requested. Follow it with `zefir update status` (on the server: \
             journalctl -u zefir-updater -f)."
        )?,
        None => writeln!(
            ctx.out,
            "Updating the agents, one node at a time. Follow it with `zefir update status`."
        )?,
    }
    Ok(())
}

async fn settings(
    ctx: &mut Ctx<'_>,
    mode: Option<String>,
    window: Option<String>,
) -> Result<(), CliError> {
    let status = ctx.client.get(&["update"], &[]).await?;
    let current = &status["settings"];
    if mode.is_none() && window.is_none() {
        if ctx.json {
            return ctx.print_json(current);
        }
        writeln!(
            ctx.out,
            "Mode: {} (window {}-{} UTC)",
            text(current, "mode"),
            text(&current["window"], "start"),
            text(&current["window"], "end")
        )?;
        return Ok(());
    }
    let mode = match mode {
        Some(mode) => mode
            .parse::<UpdateMode>()
            .map_err(|e| CliError::usage(e.to_string()))?
            .as_str()
            .to_owned(),
        None => text(current, "mode").to_owned(),
    };
    let (start, end) = match window {
        Some(window) => {
            let window =
                MaintenanceWindow::parse(&window).map_err(|e| CliError::usage(e.to_string()))?;
            (window.start(), window.end())
        }
        None => (
            text(&current["window"], "start").to_owned(),
            text(&current["window"], "end").to_owned(),
        ),
    };
    let saved = ctx
        .client
        .put(
            &["update", "settings"],
            &json!({ "mode": mode, "window": { "start": start, "end": end } }),
        )
        .await?
        .unwrap_or(Value::Null);
    if ctx.json {
        return ctx.print_json(&saved);
    }
    writeln!(
        ctx.out,
        "Updates: {} (window {}-{} UTC).",
        text(&saved, "mode"),
        text(&saved["window"], "start"),
        text(&saved["window"], "end")
    )?;
    Ok(())
}
