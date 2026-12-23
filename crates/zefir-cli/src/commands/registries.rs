//! `registries list|add|remove`: credentials of private container registries.
//! Passwords are write-only: the CLI never prints one, and never takes one
//! from the command line (it would land in the shell history and the process
//! list).

use std::io::{IsTerminal as _, Read as _};

use serde_json::json;

use super::Ctx;
use super::secrets::strip_newline;
use crate::cli::RegistriesCommand;
use crate::client::decode;
use crate::error::CliError;
use crate::model::Registry;
use crate::output::Table;
use crate::time::{fmt_ago, now_ms};

/// `zefir registries …`.
pub async fn run(ctx: &mut Ctx<'_>, command: RegistriesCommand) -> Result<(), CliError> {
    match command {
        RegistriesCommand::List => list(ctx).await,
        RegistriesCommand::Add {
            host,
            username,
            password_stdin,
        } => {
            let password = read_password(&host, password_stdin)?;
            add(ctx, &host, &username, password).await
        }
        RegistriesCommand::Remove { host } => remove(ctx, &host).await,
    }
}

/// Reads the password from standard input (when asked, or when it is not a
/// terminal) or prompts for it without echo.
fn read_password(host: &str, from_stdin: bool) -> Result<String, CliError> {
    let password = if from_stdin || !std::io::stdin().is_terminal() {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        strip_newline(text)
    } else {
        rpassword::prompt_password(format!("Password or token for {host}: "))?
    };
    if password.is_empty() {
        return Err(CliError::usage(format!("the password for {host} is empty")));
    }
    Ok(password)
}

async fn list(ctx: &mut Ctx<'_>) -> Result<(), CliError> {
    let raw = ctx.client.get(&["registries"], &[]).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let registries: Vec<Registry> = decode(&raw)?;
    if registries.is_empty() {
        writeln!(
            ctx.out,
            "No registry credentials. Add one with `zefir registries add <host> --username <user>`."
        )?;
        return Ok(());
    }
    let now = now_ms();
    let mut table = Table::new(&["HOST", "USERNAME", "UPDATED"]);
    for r in &registries {
        table.row(vec![
            r.host.clone(),
            r.username.clone(),
            fmt_ago(r.updated_at, now),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

async fn add(
    ctx: &mut Ctx<'_>,
    host: &str,
    username: &str,
    password: String,
) -> Result<(), CliError> {
    let response = ctx
        .client
        .put(
            &["registries", host],
            &json!({ "username": username, "password": password }),
        )
        .await?;
    if ctx.json {
        if let Some(raw) = response {
            ctx.print_json(&raw)?;
        }
        return Ok(());
    }
    let saved: Option<Registry> = response.as_ref().map(decode).transpose()?;
    let host = saved.map_or_else(|| host.to_owned(), |r| r.host);
    writeln!(
        ctx.out,
        "Saved the credential of {host} for {username}. It is used from the next deployment of an image of {host}."
    )?;
    Ok(())
}

async fn remove(ctx: &mut Ctx<'_>, host: &str) -> Result<(), CliError> {
    ctx.client.delete(&["registries", host]).await?;
    if !ctx.json {
        writeln!(ctx.out, "Removed the credential of {host}.")?;
    }
    Ok(())
}
