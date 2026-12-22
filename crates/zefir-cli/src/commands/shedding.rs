//! `shedding status|pause|resume|release-all` (see `docs/shedding.md`).

use super::{Ctx, body};
use crate::cli::SheddingCommand;
use crate::client::decode;
use crate::error::CliError;
use crate::model::ShedStatus;
use crate::output::{Table, write_fields};
use crate::time::{fmt_ago, now_ms};

/// `zefir shedding …`. Actions print the resulting status.
pub async fn run(ctx: &mut Ctx<'_>, command: SheddingCommand) -> Result<(), CliError> {
    let (raw, done) = match command {
        SheddingCommand::Status => (ctx.client.get(&["shedding", "status"], &[]).await?, None),
        SheddingCommand::Pause => (
            body(ctx.client.post(&["shedding", "pause"], None).await?)?,
            Some("Shedding paused: no automatic action until `zefir shedding resume`."),
        ),
        SheddingCommand::Resume => (
            body(ctx.client.post(&["shedding", "resume"], None).await?)?,
            Some("Shedding resumed."),
        ),
        SheddingCommand::ReleaseAll => (
            body(ctx.client.post(&["shedding", "release-all"], None).await?)?,
            Some("Released every shed service."),
        ),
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
    write_fields(
        ctx.out,
        &[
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
        ],
    )?;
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
