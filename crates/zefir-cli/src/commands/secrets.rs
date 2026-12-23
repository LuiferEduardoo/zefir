//! `secrets list|set|unset`. Values are write-only: the CLI never prints one,
//! and never takes one from the command line (it would land in the shell
//! history and the process list).

use std::io::{IsTerminal as _, Read as _};

use serde_json::json;

use super::Ctx;
use crate::cli::SecretsCommand;
use crate::client::decode;
use crate::error::CliError;
use crate::model::Secret;
use crate::output::Table;
use crate::target::SecretScope;
use crate::time::{fmt_ago, now_ms};

/// `zefir secrets …`.
pub async fn run(ctx: &mut Ctx<'_>, command: SecretsCommand) -> Result<(), CliError> {
    match command {
        SecretsCommand::List { scope } => list(ctx, &scope).await,
        SecretsCommand::Set { scope, key, stdin } => {
            let value = read_value(&key, stdin)?;
            set(ctx, &scope, &key, value).await
        }
        SecretsCommand::Unset { scope, key } => unset(ctx, &scope, &key).await,
    }
}

/// Removes one trailing line ending (`echo value | zefir secrets set …`).
pub(super) fn strip_newline(mut value: String) -> String {
    if value.ends_with('\n') {
        value.pop();
        if value.ends_with('\r') {
            value.pop();
        }
    }
    value
}

/// Reads the value from standard input (when asked, or when it is not a
/// terminal) or prompts for it without echo.
fn read_value(key: &str, from_stdin: bool) -> Result<String, CliError> {
    let value = if from_stdin || !std::io::stdin().is_terminal() {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        strip_newline(text)
    } else {
        rpassword::prompt_password(format!("Value of {key}: "))?
    };
    if value.is_empty() {
        return Err(CliError::usage(format!("the value of {key} is empty")));
    }
    Ok(value)
}

async fn list(ctx: &mut Ctx<'_>, scope: &SecretScope) -> Result<(), CliError> {
    let raw = ctx.client.get(&scope.segments(), &[]).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let secrets: Vec<Secret> = decode(&raw)?;
    if secrets.is_empty() {
        writeln!(ctx.out, "No secrets in {scope}.")?;
        return Ok(());
    }
    let now = now_ms();
    let mut table = Table::new(&["KEY", "SCOPE", "UPDATED"]);
    for s in &secrets {
        table.row(vec![
            s.key.clone(),
            s.scope.clone(),
            fmt_ago(s.updated_at, now),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

async fn set(
    ctx: &mut Ctx<'_>,
    scope: &SecretScope,
    key: &str,
    value: String,
) -> Result<(), CliError> {
    let mut segments = scope.segments();
    segments.push(key);
    let response = ctx
        .client
        .put(&segments, &json!({ "value": value }))
        .await?;
    if ctx.json {
        if let Some(raw) = response {
            ctx.print_json(&raw)?;
        }
        return Ok(());
    }
    writeln!(
        ctx.out,
        "Set {key} in {scope}. It takes effect at the next deployment."
    )?;
    Ok(())
}

async fn unset(ctx: &mut Ctx<'_>, scope: &SecretScope, key: &str) -> Result<(), CliError> {
    let mut segments = scope.segments();
    segments.push(key);
    ctx.client.delete(&segments).await?;
    if !ctx.json {
        writeln!(ctx.out, "Deleted {key} from {scope}.")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_one_line_ending() {
        assert_eq!(strip_newline("v\n".into()), "v");
        assert_eq!(strip_newline("v\r\n".into()), "v");
        assert_eq!(strip_newline("v\n\n".into()), "v\n");
        assert_eq!(strip_newline("multi\nline".into()), "multi\nline");
    }
}
