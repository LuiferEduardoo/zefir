//! `compose preview|import`: a Docker Compose file as a new project.
//!
//! The server plans; the command reads the files. Env files are only read from
//! the directory of the Compose file: a file from the internet could otherwise
//! name `~/.aws/credentials` and have it sent.

use std::collections::BTreeMap;
use std::io::{BufRead as _, IsTerminal as _};
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::catalog::follow;
use super::{Ctx, body};
use crate::cli::{ComposeCommand, ComposeFileArgs, ComposeImportArgs};
use crate::client::decode;
use crate::error::CliError;
use crate::model::{ComposePreview, Instantiation};
use crate::output::{Table, or_dash};

/// The variables Compose reads on its own.
const DOTENV: &str = ".env";

/// `zefir compose …`.
pub async fn run(ctx: &mut Ctx<'_>, command: ComposeCommand) -> Result<(), CliError> {
    match command {
        ComposeCommand::Preview { file, project } => {
            let project = project.unwrap_or_else(|| directory_name(&file.file));
            let (_, raw) = plan(ctx, &file, &project, None).await?;
            let preview: ComposePreview = decode(&raw)?;
            if ctx.json {
                ctx.print_json(&raw)?;
            } else {
                show(ctx, &preview)?;
            }
            importable(&preview)
        }
        ComposeCommand::Import(args) => import(ctx, &args).await,
    }
}

/// Compose names a project after its directory.
fn directory_name(file: &Path) -> String {
    let directory = file.canonicalize().ok();
    let name = directory
        .as_deref()
        .and_then(Path::parent)
        .and_then(Path::file_name)
        .map(|name| name.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    let slug: String = name
        .split(|c: char| !(c.is_ascii_lowercase() || c.is_ascii_digit()))
        .filter(|word| !word.is_empty())
        .collect::<Vec<_>>()
        .join("-")
        .trim_start_matches(|c: char| !c.is_ascii_lowercase())
        .chars()
        .take(20)
        .collect();
    match slug.trim_end_matches('-') {
        "" => "app".to_owned(),
        slug => slug.to_owned(),
    }
}

fn importable(preview: &ComposePreview) -> Result<(), CliError> {
    if preview.digest.is_some() {
        return Ok(());
    }
    let blockers = preview.findings.iter().filter(|f| f.level == "blocker");
    let problems = blockers.count() + preview.conflicts.len();
    Err(CliError::Failed(format!(
        "the file cannot be imported as it is: {problems} problem(s) to solve first"
    )))
}

/// Previews the file, adding the env files it names; returns the request that
/// was previewed and the answer.
async fn plan(
    ctx: &mut Ctx<'_>,
    args: &ComposeFileArgs,
    project: &str,
    name: Option<&str>,
) -> Result<(Value, Value), CliError> {
    let directory = args
        .file
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
        .canonicalize()?;
    let given = given_files(&args.env_files)?;
    let mut request = request(args, project, name)?;
    let mut read = Vec::new();
    if let Some(text) = env_file(DOTENV, &given, &directory)? {
        request["env"] = json!(text);
        read.push(DOTENV.to_owned());
    }
    let mut files = BTreeMap::new();
    let mut raw = preview(ctx, &request).await?;
    let named: ComposePreview = decode(&raw)?;
    for file in named.env_files {
        if let Some(text) = env_file(&file.path, &given, &directory)? {
            read.push(file.path.clone());
            files.insert(file.path, text);
        } else if !ctx.json {
            writeln!(
                ctx.err,
                "`{}` was not found next to the Compose file; give it with --env-file",
                clean(&file.path)
            )?;
        }
    }
    // One given for a path the file does not name is for the server to refuse.
    for name in given.keys().filter(|name| *name != DOTENV) {
        if !files.contains_key(name)
            && let Some(text) = env_file(name, &given, &directory)?
        {
            files.insert(name.clone(), text);
        }
    }
    if !files.is_empty() {
        request["env_files"] = json!(files);
        raw = preview(ctx, &request).await?;
    }
    if !ctx.json && !read.is_empty() {
        let read: Vec<String> = read.iter().map(|path| clean(path)).collect();
        writeln!(ctx.err, "Variables read from: {}", read.join(", "))?;
    }
    Ok((request, raw))
}

async fn preview(ctx: &Ctx<'_>, request: &Value) -> Result<Value, CliError> {
    let answer = ctx
        .client
        .post(&["compose", "preview"], &[], Some(request))
        .await?;
    Ok(body(answer)?)
}

fn request(args: &ComposeFileArgs, project: &str, name: Option<&str>) -> Result<Value, CliError> {
    let file = std::fs::read_to_string(&args.file)
        .map_err(|e| CliError::Failed(format!("cannot read {}: {e}", args.file.display())))?;
    let mut services: BTreeMap<String, Value> = BTreeMap::new();
    for pair in &args.domains {
        let (service, domain) = split("--domain", pair, '=')?;
        let service = services.entry(service).or_insert_with(|| json!({}));
        match service["domains"].as_array_mut() {
            Some(domains) => domains.push(json!(domain)),
            None => service["domains"] = json!([domain]),
        }
    }
    for (option, field, pairs) in [
        ("--port", "port", &args.ports),
        ("--probe-port", "probe_port", &args.probe_ports),
    ] {
        for pair in pairs {
            let (service, port) = split(option, pair, '=')?;
            let port: u16 = port
                .parse()
                .map_err(|_| CliError::usage(format!("{option} `{pair}`: not a port")))?;
            services.entry(service).or_insert_with(|| json!({}))[field] = json!(port);
        }
    }
    for (option, secret, names) in [
        ("--secret", true, &args.secrets),
        ("--plain", false, &args.plain),
    ] {
        for name in names {
            let (service, variable) = split(option, name, '/')?;
            services.entry(service).or_insert_with(|| json!({}))["secrets"][variable] =
                json!(secret);
        }
    }
    let mut request = json!({
        "project": project,
        "file": file,
        "services": services,
        "profiles": args.profiles,
        "empty_volumes": args.empty_volumes,
        "host_paths": args.host_paths,
    });
    if let Some(node) = &args.node {
        request["node"] = json!(node);
    }
    if let Some(name) = name {
        request["display_name"] = json!(name);
    }
    Ok(request)
}

fn split(option: &str, text: &str, separator: char) -> Result<(String, String), CliError> {
    text.split_once(separator)
        .filter(|(left, right)| !left.is_empty() && !right.is_empty())
        .map(|(left, right)| (left.to_owned(), right.to_owned()))
        .ok_or_else(|| {
            CliError::usage(format!(
                "{option} `{text}`: expected service{separator}value"
            ))
        })
}

/// `--env-file NAME=PATH`.
fn given_files(values: &[String]) -> Result<BTreeMap<String, PathBuf>, CliError> {
    values
        .iter()
        .map(|pair| split("--env-file", pair, '=').map(|(name, path)| (name, path.into())))
        .collect()
}

/// The contents of an env file: the one the user gave, or the one next to the
/// Compose file. `None` if there is none.
fn env_file(
    name: &str,
    given: &BTreeMap<String, PathBuf>,
    directory: &Path,
) -> Result<Option<String>, CliError> {
    let failed = |path: &Path, e: &std::io::Error| {
        CliError::Failed(format!("cannot read {}: {e}", path.display()))
    };
    if let Some(path) = given.get(name) {
        return std::fs::read_to_string(path)
            .map(Some)
            .map_err(|e| failed(path, &e));
    }
    // Resolved, so that neither `..` nor a symlink leads out of the directory.
    let Ok(path) = directory.join(name).canonicalize() else {
        return Ok(None);
    };
    if !path.starts_with(directory) {
        return Err(CliError::Failed(format!(
            "`{}` is outside of the directory of the Compose file, so it was not read; if you \
             want to use it, give it with --env-file",
            clean(name)
        )));
    }
    if !path.is_file() {
        return Ok(None);
    }
    std::fs::read_to_string(&path)
        .map(Some)
        .map_err(|e| failed(&path, &e))
}

async fn import(ctx: &mut Ctx<'_>, args: &ComposeImportArgs) -> Result<(), CliError> {
    let (mut request, raw) = plan(ctx, &args.file, &args.project, args.name.as_deref()).await?;
    let preview: ComposePreview = decode(&raw)?;
    if !ctx.json {
        show(ctx, &preview)?;
    }
    importable(&preview)?;
    if !args.yes && !confirm(ctx, &args.project)? {
        writeln!(ctx.out, "Nothing was created.")?;
        return Ok(());
    }
    request["digest"] = json!(preview.digest);
    let raw = body(
        ctx.client
            .post(&["compose", "import"], &[], Some(&request))
            .await?,
    )?;
    let created: Instantiation = decode(&raw)?;
    if ctx.json {
        ctx.print_json(&raw)?;
    } else {
        writeln!(
            ctx.out,
            "\nCreated project {} with {} service(s); deploying in this order: {}.",
            created.project.name,
            created.services.len(),
            order(&created.deploy_order)
        )?;
        ctx.out.flush()?;
    }
    if args.follow.follow {
        follow(ctx, &created, &args.follow).await?;
    } else if !ctx.json {
        writeln!(ctx.out, "Follow the deployments with `zefir ps`.")?;
    }
    Ok(())
}

fn confirm(ctx: &mut Ctx<'_>, project: &str) -> Result<bool, CliError> {
    if !std::io::stdin().is_terminal() {
        return Err(CliError::usage(
            "nothing was created: pass --yes to confirm without a terminal",
        ));
    }
    write!(ctx.out, "\nCreate project {project} and deploy it? [y/N] ")?;
    ctx.out.flush()?;
    let mut answer = String::new();
    std::io::stdin().lock().read_line(&mut answer)?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes"))
}

fn order(levels: &[Vec<String>]) -> String {
    let levels: Vec<String> = levels.iter().map(|level| level.join(" + ")).collect();
    clean(&levels.join(" → "))
}

/// Text of the file without control characters, which could drive the terminal.
fn clean(text: &str) -> String {
    text.chars()
        .map(|c| if c.is_control() { '\u{fffd}' } else { c })
        .collect()
}

fn show(ctx: &mut Ctx<'_>, preview: &ComposePreview) -> Result<(), CliError> {
    for (level, title) in [
        ("blocker", "To solve before importing"),
        ("warning", "Warnings"),
        ("note", "Notes"),
    ] {
        let findings: Vec<_> = preview
            .findings
            .iter()
            .filter(|f| f.level == level)
            .collect();
        let conflicts: &[String] = if level == "blocker" {
            &preview.conflicts
        } else {
            &[]
        };
        if findings.is_empty() && conflicts.is_empty() {
            continue;
        }
        writeln!(ctx.out, "{title}:")?;
        for conflict in conflicts {
            writeln!(ctx.out, "  - {}", clean(conflict))?;
        }
        for finding in findings {
            let line = finding.line.map(|line| format!("line {line}, "));
            let service = finding.service.as_deref().map(|s| format!("{s}: "));
            writeln!(
                ctx.out,
                "  - {}{}{}",
                line.unwrap_or_default(),
                clean(&service.unwrap_or_default()),
                clean(&finding.message)
            )?;
        }
        writeln!(ctx.out)?;
    }
    if preview.hidden_findings > 0 {
        writeln!(ctx.out, "And {} more.\n", preview.hidden_findings)?;
    }
    if preview.services.is_empty() {
        return Ok(());
    }
    let mut services = Table::new(&["SERVICE", "IMAGE", "PORT", "DOMAINS", "AFTER"]);
    let mut variables = Table::new(&["SERVICE", "VARIABLE", "VALUE"]);
    let mut volumes = Table::new(&["SERVICE", "VOLUME OR PATH", "MOUNTED AT"]);
    for service in &preview.services {
        let name = clean(&service.name);
        services.row(vec![
            name.clone(),
            or_dash(&clean(service.image.as_deref().unwrap_or_default())),
            service.port.map_or("-".to_owned(), |p| p.to_string()),
            or_dash(&clean(&service.domains.join(", "))),
            or_dash(&clean(&service.depends_on.join(", "))),
        ]);
        for variable in &service.variables {
            let value = match &variable.value {
                Some(value) => clean(value),
                None if variable.secret => "(secret)".to_owned(),
                None => "(hidden: looks like a credential)".to_owned(),
            };
            variables.row(vec![name.clone(), clean(&variable.name), value]);
        }
        for volume in &service.volumes {
            let read_only = if volume.read_only { " (read-only)" } else { "" };
            volumes.row(vec![
                name.clone(),
                clean(&volume.source),
                format!("{}{read_only}", clean(&volume.target)),
            ]);
        }
    }
    for table in [services, variables, volumes] {
        if !table.is_empty() {
            table.write(ctx.out)?;
            writeln!(ctx.out)?;
        }
    }
    if preview.services.iter().any(|s| !s.volumes.is_empty()) {
        writeln!(
            ctx.out,
            "A volume that already exists on the node is used with the data it has.\n"
        )?;
    }
    if !preview.deploy_order.is_empty() {
        writeln!(
            ctx.out,
            "Deployed in this order: {}.",
            order(&preview.deploy_order)
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_files_are_only_read_next_to_the_compose_file() {
        let root = tempfile::tempdir().unwrap();
        let inside = root.path().join("app");
        std::fs::create_dir_all(inside.join("sub")).unwrap();
        std::fs::write(root.path().join("credentials"), "KEY=hunter2").unwrap();
        std::fs::write(inside.join("web.env"), "A=1").unwrap();
        std::os::unix::fs::symlink("../credentials", inside.join("link.env")).unwrap();
        let inside = inside.canonicalize().unwrap();
        let none = BTreeMap::new();

        let read = |name: &str| env_file(name, &none, &inside);
        assert_eq!(read("./web.env").unwrap().as_deref(), Some("A=1"));
        assert_eq!(read("missing.env").unwrap(), None);
        assert_eq!(read("sub").unwrap(), None);
        let outside = root.path().join("credentials");
        for name in ["../credentials", "link.env", outside.to_str().unwrap()] {
            let error = read(name).unwrap_err().to_string();
            assert!(error.contains("outside"), "{error}");
            assert!(!error.contains("hunter2"));
        }
        let given = given_files(&[format!("../credentials={}", outside.display())]).unwrap();
        assert!(
            env_file("../credentials", &given, &inside)
                .unwrap()
                .is_some()
        );
    }

    #[test]
    fn control_characters_never_reach_the_terminal() {
        assert_eq!(clean("a\u{1b}[31mb\n"), "a\u{fffd}[31mb\u{fffd}");
    }
}
