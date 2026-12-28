//! `catalog list|show|deploy`: the one-click service catalog. `deploy` is the
//! only command that ever prints generated secrets: the API returns them once.

use std::collections::BTreeMap;
use std::time::Instant;

use serde_json::{Value, json};

use super::{Ctx, body};
use crate::cli::{CatalogCommand, CatalogDeployArgs, FollowArgs};
use crate::client::decode;
use crate::error::CliError;
use crate::model::{Deployment, Instantiation, Template};
use crate::output::{Table, or_dash, truncate, write_fields};

/// `zefir catalog …`.
pub async fn run(ctx: &mut Ctx<'_>, command: CatalogCommand) -> Result<(), CliError> {
    match command {
        CatalogCommand::List { category, search } => {
            list(ctx, category.as_deref(), search.as_deref()).await
        }
        CatalogCommand::Show { id } => show(ctx, &id).await,
        CatalogCommand::Deploy(args) => deploy(ctx, &args).await,
    }
}

async fn list(
    ctx: &mut Ctx<'_>,
    category: Option<&str>,
    search: Option<&str>,
) -> Result<(), CliError> {
    let raw = ctx.client.get(&["templates"], &[]).await?;
    let templates: Vec<Template> = decode(&raw)?;
    let search = search.map(str::to_lowercase);
    let matches: Vec<&Template> = templates
        .iter()
        .filter(|t| category.is_none_or(|c| t.category == c))
        .filter(|t| search.as_deref().is_none_or(|q| t.matches(q)))
        .collect();
    if ctx.json {
        let ids: Vec<&str> = matches.iter().map(|t| t.id.as_str()).collect();
        let filtered: Vec<&Value> = raw
            .as_array()
            .into_iter()
            .flatten()
            .filter(|t| t["id"].as_str().is_some_and(|id| ids.contains(&id)))
            .collect();
        return ctx.print_json(&json!(filtered));
    }
    if matches.is_empty() {
        writeln!(ctx.out, "No template matches.")?;
        return Ok(());
    }
    let mut table = Table::new(&["ID", "NAME", "CATEGORY", "DOMAIN", "DESCRIPTION"]);
    for t in matches {
        table.row(vec![
            t.id.clone(),
            t.name.clone(),
            t.category.clone(),
            if t.needs_domain { "yes" } else { "-" }.to_owned(),
            truncate(&t.description.en, 70),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

async fn show(ctx: &mut Ctx<'_>, id: &str) -> Result<(), CliError> {
    let raw = ctx.client.get(&["templates", id], &[]).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let t: Template = decode(&raw)?;
    let inputs = t
        .inputs
        .iter()
        .map(|i| {
            let required = if i.required { "required" } else { "optional" };
            format!("{} ({}, {required})", i.key, i.kind)
        })
        .collect::<Vec<_>>()
        .join(", ");
    write_fields(
        ctx.out,
        &[
            ("Template", format!("{} ({})", t.name, t.id)),
            ("Category", t.category.clone()),
            ("About", t.description.en.clone()),
            ("Website", t.website.clone()),
            ("Docs", t.docs.clone()),
            (
                "Domain",
                if t.needs_domain {
                    "required (--domain)".to_owned()
                } else {
                    "none: every service stays internal".to_owned()
                },
            ),
            ("Inputs", or_dash(&inputs)),
            ("Secrets", or_dash(&t.secrets.join(", "))),
            (
                "Notes",
                t.notes
                    .as_ref()
                    .map_or_else(|| "-".to_owned(), |n| n.en.clone()),
            ),
        ],
    )?;
    writeln!(ctx.out)?;
    let mut table = Table::new(&["SERVICE", "IMAGE", "PORT", "EXPOSURE", "AFTER"]);
    for s in &t.services {
        table.row(vec![
            s.name.clone(),
            s.image.clone(),
            s.port.to_string(),
            if s.public { "public" } else { "internal" }.to_owned(),
            or_dash(&s.depends_on.join(", ")),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

/// Parses the `--input key=value` options.
fn inputs(values: &[String]) -> Result<BTreeMap<String, String>, CliError> {
    values
        .iter()
        .map(|pair| {
            pair.split_once('=')
                .map(|(k, v)| (k.trim().to_owned(), v.to_owned()))
                .filter(|(k, _)| !k.is_empty())
                .ok_or_else(|| CliError::usage(format!("--input `{pair}`: expected key=value")))
        })
        .collect()
}

async fn deploy(ctx: &mut Ctx<'_>, args: &CatalogDeployArgs) -> Result<(), CliError> {
    let mut request = json!({ "project": args.project, "inputs": inputs(&args.inputs)? });
    if let Some(domain) = &args.domain {
        request["domain"] = json!(domain);
    }
    if let Some(name) = &args.name {
        request["display_name"] = json!(name);
    }
    if let Some(node) = &args.node {
        request["node"] = json!(node);
    }
    let raw = body(
        ctx.client
            .post(&["templates", &args.id, "instantiate"], &[], Some(&request))
            .await?,
    )?;
    if ctx.json {
        ctx.print_json(&raw)?;
    }
    let created: Instantiation = decode(&raw)?;
    if !ctx.json {
        writeln!(
            ctx.out,
            "Created project {} from {} with {} service(s); deploying in this order: {}.",
            created.project.name,
            args.id,
            created.services.len(),
            created
                .deploy_order
                .iter()
                .map(|level| level.join(" + "))
                .collect::<Vec<_>>()
                .join(" → ")
        )?;
        if !created.secrets.is_empty() {
            writeln!(
                ctx.out,
                "\nGenerated secrets — shown only now, save the ones you need:"
            )?;
            let mut table = Table::new(&["NAME", "VALUE", "USED BY"]);
            for s in &created.secrets {
                table.row(vec![s.name.clone(), s.value.clone(), s.used_by.join(", ")]);
            }
            table.write(ctx.out)?;
        }
        for service in &created.services {
            if let Some(connection) = &service.connection {
                writeln!(
                    ctx.out,
                    "\n{}: {} (full URL in the project secret {})",
                    service.name,
                    connection.url,
                    connection.url_secret.as_deref().unwrap_or("-")
                )?;
            }
        }
        ctx.out.flush()?;
    }
    if args.follow.follow {
        follow(ctx, &created, &args.follow).await?;
    } else if !ctx.json {
        writeln!(
            ctx.out,
            "\nFollow the deployments with `zefir ps` or rerun with --follow."
        )?;
    }
    Ok(())
}

/// Waits until every service has a succeeded deployment, or one fails.
pub(super) async fn follow(
    ctx: &mut Ctx<'_>,
    created: &Instantiation,
    args: &FollowArgs,
) -> Result<(), CliError> {
    let started = Instant::now();
    let project = created.project.name.as_str();
    let order: Vec<&str> = created
        .deploy_order
        .iter()
        .flatten()
        .map(String::as_str)
        .collect();
    let mut shown: BTreeMap<&str, String> = BTreeMap::new();
    loop {
        let mut done = 0;
        for &service in &order {
            let raw = ctx
                .client
                .get(
                    &["projects", project, "services", service, "deployments"],
                    &[("limit", "1".to_owned())],
                )
                .await?;
            let latest: Option<Deployment> = decode::<Vec<Deployment>>(&raw)?.into_iter().next();
            let status = latest
                .as_ref()
                .map_or_else(|| "waiting".to_owned(), |d| d.status.clone());
            if !ctx.json && shown.get(service) != Some(&status) {
                writeln!(ctx.out, "{service}: {status}")?;
                ctx.out.flush()?;
                shown.insert(service, status.clone());
            }
            match latest {
                Some(d) if d.status == "succeeded" => done += 1,
                Some(d) if d.is_finished() => {
                    return Err(CliError::Failed(format!(
                        "{service} {}: {}; the services that depend on it were not deployed",
                        d.status,
                        d.error.as_deref().unwrap_or("no error reported")
                    )));
                }
                _ => {}
            }
        }
        if done == order.len() {
            if !ctx.json {
                writeln!(ctx.out, "Every service of {project} is deployed.")?;
            }
            return Ok(());
        }
        if let Some(timeout) = args.timeout
            && started.elapsed() >= timeout
        {
            return Err(CliError::Failed(format!(
                "gave up following after {}s; the deployments continue",
                timeout.as_secs()
            )));
        }
        tokio::time::sleep(args.poll_interval).await;
    }
}
