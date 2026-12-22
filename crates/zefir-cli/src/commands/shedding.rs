//! `shedding [--node NAME] status|pause|resume|release-all` (see
//! `docs/shedding.md`).

use super::{Ctx, body};
use crate::cli::{SheddingArgs, SheddingCommand};
use crate::client::decode;
use crate::error::CliError;
use crate::model::ShedStatus;
use crate::output::{Table, write_fields};
use crate::time::{fmt_ago, now_ms};

/// `zefir shedding …`. Actions print the resulting status. With `--node`,
/// the node's shedder (`/nodes/{node}/shedding/…`), otherwise the default
/// node's (`/shedding/…`).
pub async fn run(ctx: &mut Ctx<'_>, args: SheddingArgs) -> Result<(), CliError> {
    let mut path: Vec<&str> = match &args.node {
        Some(node) => vec!["nodes", node, "shedding"],
        None => vec!["shedding"],
    };
    let (action, done) = match args.command {
        SheddingCommand::Status => ("status", None),
        SheddingCommand::Pause => (
            "pause",
            Some("Shedding paused: no automatic action until `zefir shedding resume`."),
        ),
        SheddingCommand::Resume => ("resume", Some("Shedding resumed.")),
        SheddingCommand::ReleaseAll => ("release-all", Some("Released every shed service.")),
    };
    path.push(action);
    let raw = if done.is_some() {
        body(ctx.client.post(&path, &[], None).await?)?
    } else {
        ctx.client.get(&path, &[]).await?
    };
    if ctx.json {
        return ctx.print_json(&raw);
    }
    if let Some(done) = done {
        writeln!(ctx.out, "{done}\n")?;
    }
    let status: ShedStatus = decode(&raw)?;
    let now = now_ms();
    let last_action = status.last_action.as_ref().map_or_else(
        || "-".to_owned(),
        |a| {
            let services: Vec<String> = a
                .services
                .iter()
                .map(crate::model::ServiceRef::label)
                .collect();
            format!(
                "{} {} ({})",
                a.kind,
                fmt_ago(a.at, now),
                services.join(", ")
            )
        },
    );
    let mut fields = Vec::new();
    if let Some(node) = &args.node {
        fields.push(("Node", node.clone()));
    }
    fields.extend([
        (
            "Enabled",
            format!(
                "{} (policy from {})",
                if status.enabled { "yes" } else { "no" },
                status.policy_source
            ),
        ),
        (
            "Paused",
            if status.paused { "yes" } else { "no" }.to_owned(),
        ),
        (
            "Phase",
            format!("{} since {}", status.phase, fmt_ago(status.since, now)),
        ),
        ("Last action", last_action),
    ]);
    write_fields(ctx.out, &fields)?;
    if !status.shed.is_empty() {
        writeln!(ctx.out)?;
        let mut table = Table::new(&["SHED SERVICE", "TIER", "SINCE"]);
        for e in &status.shed {
            table.row(vec![
                format!("{}/{}", e.project, e.name),
                e.tier.clone(),
                fmt_ago(e.since, now),
            ]);
        }
        table.write(ctx.out)?;
    }
    if !status.pinned.is_empty() {
        writeln!(
            ctx.out,
            "\n{} service(s) pinned (started by an operator while shed).",
            status.pinned.len()
        )?;
    }
    Ok(())
}
