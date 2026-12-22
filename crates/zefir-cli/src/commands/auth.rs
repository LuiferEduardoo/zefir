//! `login`, `logout`, `whoami` and `config`.

use std::io::{IsTerminal as _, Read as _, Write};

use serde_json::json;

use super::Ctx;
use crate::cli::{ConfigCommand, GlobalArgs, LoginArgs};
use crate::client::{Client, decode};
use crate::config::{self, ConfigError, ConfigFile, Profile, TokenSource, mask_token};
use crate::error::CliError;
use crate::model::Principal;
use crate::output::{Table, or_dash, write_fields, write_json};
use crate::time::{fmt_ago_opt, now_ms};

/// Describes a principal: `token "ci" (deploy)`.
fn describe(principal: &Principal) -> String {
    let scopes = principal.scopes.join(", ");
    match (&principal.token, &principal.user) {
        (Some(token), _) => format!("token {:?} ({scopes})", token.name),
        (None, Some(user)) => format!("user {:?} ({scopes})", user.username),
        (None, None) => format!("{} ({scopes})", principal.kind),
    }
}

/// Reads the token to save: standard input when asked or when it is not a
/// terminal, else a prompt without echo.
fn read_token(from_stdin: bool) -> Result<String, CliError> {
    let token = if from_stdin || !std::io::stdin().is_terminal() {
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        text
    } else {
        rpassword::prompt_password("API token: ")?
    };
    let token = token.trim().to_owned();
    if token.is_empty() {
        return Err(CliError::usage("no token given"));
    }
    Ok(token)
}

/// `zefir login`: checks the URL and token with `GET /auth/session`, then
/// saves them in the profile. The first profile saved becomes the default.
pub async fn login(
    global: &GlobalArgs,
    args: &LoginArgs,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let path = config::config_path(global.config.as_deref())?;
    let mut file = ConfigFile::load(&path)?;
    let profile = file.profile_name(global.profile.as_deref());
    let stored = file.profiles.get(&profile).cloned().unwrap_or_default();
    let url = global
        .url
        .clone()
        .or(stored.url)
        .map(|u| u.trim().trim_end_matches('/').to_owned())
        .filter(|u| !u.is_empty())
        .ok_or_else(|| ConfigError::NoUrl {
            profile: profile.clone(),
        })?;
    let token = match global.token.as_deref().map(str::trim) {
        Some(token) if !token.is_empty() => token.to_owned(),
        _ => read_token(args.token_stdin)?,
    };

    let client = Client::new(&url, Some(token.clone()))?;
    let raw = client.get(&["auth", "session"], &[]).await?;
    let principal: Principal = decode(&raw)?;

    file.profiles.insert(
        profile.clone(),
        Profile {
            url: Some(url.clone()),
            token: Some(token),
        },
    );
    if !file.profiles.contains_key(&file.profile_name(None)) {
        file.default_profile = Some(profile.clone());
    }
    file.save(&path)?;

    if global.json {
        write_json(out, &raw)?;
    } else {
        writeln!(
            out,
            "Logged in to {url} as {}. Saved profile {profile:?} in {}.",
            describe(&principal),
            path.display()
        )?;
    }
    Ok(())
}

/// `zefir logout`: forgets the profile's token (the URL is kept).
pub fn logout(global: &GlobalArgs, out: &mut dyn Write) -> Result<(), CliError> {
    let path = config::config_path(global.config.as_deref())?;
    let mut file = ConfigFile::load(&path)?;
    let profile = file.profile_name(global.profile.as_deref());
    let removed = file
        .profiles
        .get_mut(&profile)
        .and_then(|p| p.token.take())
        .is_some();
    if !removed {
        return Err(CliError::usage(format!(
            "profile {profile:?} has no saved token"
        )));
    }
    file.save(&path)?;
    if !global.json {
        writeln!(
            out,
            "Removed the token of profile {profile:?}. It is still valid on the server: \
             revoke it from the dashboard (Settings → API tokens) if it leaked."
        )?;
    }
    Ok(())
}

/// `zefir whoami`.
pub async fn whoami(ctx: &mut Ctx<'_>) -> Result<(), CliError> {
    let raw = ctx.client.get(&["auth", "session"], &[]).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let principal: Principal = decode(&raw)?;
    let token = match (&ctx.resolved.token, ctx.resolved.token_source) {
        (Some(token), TokenSource::Override) => {
            format!("{} (--token / ZEFIR_TOKEN)", mask_token(token))
        }
        (Some(token), _) => mask_token(token),
        (None, _) => "-".to_owned(),
    };
    let expires = match principal.expires_at {
        Some(_) => fmt_ago_opt(principal.expires_at, now_ms()),
        None => "never".to_owned(),
    };
    write_fields(
        ctx.out,
        &[
            ("Profile", ctx.resolved.profile.clone()),
            ("Server", ctx.resolved.url.clone()),
            ("Principal", describe(&principal)),
            ("Token", token),
            ("Expires", expires),
        ],
    )?;
    Ok(())
}

/// `zefir config …`.
pub fn config(
    global: &GlobalArgs,
    command: ConfigCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let path = config::config_path(global.config.as_deref())?;
    match command {
        ConfigCommand::Path => {
            writeln!(out, "{}", path.display())?;
        }
        ConfigCommand::Show => {
            let file = ConfigFile::load(&path)?;
            let default = file.profile_name(None);
            if global.json {
                let profiles: serde_json::Map<String, serde_json::Value> = file
                    .profiles
                    .iter()
                    .map(|(name, p)| {
                        let token = p.token.as_deref().map(mask_token);
                        (name.clone(), json!({ "url": p.url, "token": token }))
                    })
                    .collect();
                write_json(
                    out,
                    &json!({
                        "path": path.display().to_string(),
                        "default_profile": default,
                        "profiles": profiles,
                    }),
                )?;
                return Ok(());
            }
            writeln!(out, "Configuration: {}", path.display())?;
            if file.profiles.is_empty() {
                writeln!(out, "No profiles: run `zefir login --url <URL>`.")?;
                return Ok(());
            }
            let mut table = Table::new(&["", "PROFILE", "URL", "TOKEN"]);
            for (name, p) in &file.profiles {
                table.row(vec![
                    if *name == default { "*" } else { "" }.to_owned(),
                    name.clone(),
                    or_dash(p.url.as_deref().unwrap_or("")),
                    p.token
                        .as_deref()
                        .map_or_else(|| "-".to_owned(), mask_token),
                ]);
            }
            table.write(out)?;
        }
        ConfigCommand::Use { profile } => {
            let mut file = ConfigFile::load(&path)?;
            if !file.profiles.contains_key(&profile) {
                return Err(CliError::usage(format!(
                    "no profile {profile:?} in {}",
                    path.display()
                )));
            }
            file.default_profile = Some(profile.clone());
            file.save(&path)?;
            if !global.json {
                writeln!(out, "Default profile is now {profile:?}.")?;
            }
        }
        ConfigCommand::Remove { profile } => {
            let mut file = ConfigFile::load(&path)?;
            if file.profiles.remove(&profile).is_none() {
                return Err(CliError::usage(format!(
                    "no profile {profile:?} in {}",
                    path.display()
                )));
            }
            if file.default_profile.as_deref() == Some(profile.as_str()) {
                file.default_profile = None;
            }
            file.save(&path)?;
            if !global.json {
                writeln!(out, "Removed profile {profile:?}.")?;
            }
        }
    }
    Ok(())
}
