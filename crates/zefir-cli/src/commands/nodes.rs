//! `nodes list|show|token|tags|revoke` (see `docs/multi-server.md`).

use serde_json::{Value, json};

use super::{Ctx, body};
use crate::cli::{NodesCommand, TagsCommand, TokenCommand};
use crate::client::decode;
use crate::error::CliError;
use crate::model::{CreatedEnrollToken, EnrollToken, Node};
use crate::output::{Table, or_dash, truncate, write_fields};
use crate::time::{fmt_ago, fmt_ago_opt, now_ms};

/// `zefir nodes …`.
pub async fn run(ctx: &mut Ctx<'_>, command: NodesCommand) -> Result<(), CliError> {
    match command {
        NodesCommand::List => list(ctx).await,
        NodesCommand::Show { node } => show(ctx, &node).await,
        NodesCommand::Token(command) => token(ctx, command).await,
        NodesCommand::Tags(TagsCommand::Set { node, tags, clear }) => {
            let tags = if clear { Vec::new() } else { tags };
            set_tags(ctx, &node, &tags).await
        }
        NodesCommand::Revoke { node } => revoke(ctx, &node).await,
    }
}

/// `online`, `offline`, `pending` or `revoked`, plus `(local)` for the
/// Control Plane's own node.
fn status_label(node: &Node) -> String {
    if node.local {
        format!("{} (local)", node.status)
    } else {
        node.status.clone()
    }
}

/// `yes`/`no`, `-` when unknown.
fn yes_no(value: Option<bool>) -> String {
    match value {
        Some(true) => "yes".to_owned(),
        Some(false) => "no".to_owned(),
        None => "-".to_owned(),
    }
}

/// The heartbeat as `online 5s ago`, or `-` without monitoring.
fn heartbeat_label(node: &Node, now: i64) -> String {
    node.heartbeat.as_ref().map_or_else(
        || "-".to_owned(),
        |h| format!("{} {}", h.status, fmt_ago(h.last_seen, now)),
    )
}

/// `zefir nodes list`.
async fn list(ctx: &mut Ctx<'_>) -> Result<(), CliError> {
    let raw = ctx.client.get(&["nodes"], &[]).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let nodes: Vec<Node> = decode(&raw)?;
    if nodes.is_empty() {
        writeln!(ctx.out, "No nodes.")?;
        return Ok(());
    }
    let now = now_ms();
    let mut table = Table::new(&[
        "NAME",
        "STATUS",
        "CONNECTED",
        "HEARTBEAT",
        "TAGS",
        "VERSION",
        "LAST SEEN",
        "CERT EXPIRES",
    ]);
    for n in &nodes {
        table.row(vec![
            n.name.clone(),
            status_label(n),
            yes_no(n.connected),
            heartbeat_label(n, now),
            or_dash(&n.tags.join(",")),
            or_dash(n.agent_version.as_deref().unwrap_or("")),
            fmt_ago_opt(n.last_seen_at, now),
            fmt_ago_opt(n.cert_not_after, now),
        ]);
    }
    table.write(ctx.out)?;
    Ok(())
}

/// The fields of a node, shared by `show`, `tags set` and `revoke`.
fn node_fields(node: &Node, now: i64) -> Vec<(&'static str, String)> {
    let mut fields = vec![
        ("Node", node.name.clone()),
        ("Id", node.id.clone()),
        ("Status", status_label(node)),
    ];
    if node.connected.is_some() {
        fields.push(("Connected", yes_no(node.connected)));
        fields.push(("Heartbeat", heartbeat_label(node, now)));
    }
    fields.extend([
        ("Tags", or_dash(&node.tags.join(", "))),
        (
            "Agent",
            or_dash(node.agent_version.as_deref().unwrap_or("")),
        ),
        ("Last seen", fmt_ago_opt(node.last_seen_at, now)),
        (
            "Certificate",
            node.cert_fingerprint.as_deref().map_or_else(
                || "-".to_owned(),
                |f| {
                    format!(
                        "{} (expires {})",
                        truncate(f, 19),
                        fmt_ago_opt(node.cert_not_after, now)
                    )
                },
            ),
        ),
        ("Enrolled", fmt_ago(node.created_at, now)),
    ]);
    fields
}

/// `zefir nodes show <node>`.
async fn show(ctx: &mut Ctx<'_>, node: &str) -> Result<(), CliError> {
    let raw = ctx.client.get(&["nodes", node], &[]).await?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let node: Node = decode(&raw)?;
    let now = now_ms();
    let mut fields = node_fields(&node, now);
    let services: Vec<String> = node
        .services
        .iter()
        .map(crate::model::ServiceRef::label)
        .collect();
    fields.push(("Services", or_dash(&services.join(", "))));
    write_fields(ctx.out, &fields)?;
    Ok(())
}

/// `zefir nodes tags set <node> <tag>… | --clear`.
async fn set_tags(ctx: &mut Ctx<'_>, node: &str, tags: &[String]) -> Result<(), CliError> {
    let raw = body(
        ctx.client
            .put(&["nodes", node, "tags"], &json!({ "tags": tags }))
            .await?,
    )?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let node: Node = decode(&raw)?;
    writeln!(
        ctx.out,
        "Tags of node {} set to: {}.",
        node.name,
        if node.tags.is_empty() {
            "(none)".to_owned()
        } else {
            node.tags.join(", ")
        }
    )?;
    Ok(())
}

/// `zefir nodes revoke <node>`.
async fn revoke(ctx: &mut Ctx<'_>, node: &str) -> Result<(), CliError> {
    let raw = body(ctx.client.delete(&["nodes", node]).await?)?;
    if ctx.json {
        return ctx.print_json(&raw);
    }
    let node: Node = decode(&raw)?;
    writeln!(
        ctx.out,
        "Revoked node {}: its session is closed and its certificates are refused.",
        node.name
    )?;
    Ok(())
}

/// `zefir nodes token …`.
async fn token(ctx: &mut Ctx<'_>, command: TokenCommand) -> Result<(), CliError> {
    match command {
        TokenCommand::Create { name, tags, ttl } => {
            let mut request = json!({ "tags": tags });
            if let Some(name) = name {
                request["name"] = Value::String(name);
            }
            if let Some(ttl) = ttl {
                request["ttl_secs"] = json!(ttl.as_secs());
            }
            let raw = body(
                ctx.client
                    .post(&["nodes", "enroll-tokens"], &[], Some(&request))
                    .await?,
            )?;
            if ctx.json {
                return ctx.print_json(&raw);
            }
            let created: CreatedEnrollToken = decode(&raw)?;
            let now = now_ms();
            write_fields(
                ctx.out,
                &[
                    ("Token", created.value.clone()),
                    ("Id", created.token.id.clone()),
                    (
                        "Node name",
                        created
                            .token
                            .node_name
                            .clone()
                            .unwrap_or_else(|| "(chosen by the agent)".to_owned()),
                    ),
                    ("Tags", or_dash(&created.token.tags.join(", "))),
                    ("Expires", fmt_ago(created.token.expires_at, now)),
                    ("CA SHA-256", created.ca_sha256.clone()),
                ],
            )?;
            writeln!(ctx.out)?;
            match &created.install_command {
                Some(command) => writeln!(ctx.out, "On the new node, run:\n\n  {command}\n")?,
                None => writeln!(
                    ctx.out,
                    "On the new node, run (the server has no grpc.server_names, so fill in \
                     its gRPC URL):\n\n  zefir-agent enroll --cp https://<control-plane>:8444 \
                     --token {} --ca-sha256 {}\n",
                    created.value, created.ca_sha256
                )?,
            }
            writeln!(
                ctx.out,
                "The token is shown only once; it enrolls one node before it expires."
            )?;
            Ok(())
        }
        TokenCommand::List => {
            let raw = ctx.client.get(&["nodes", "enroll-tokens"], &[]).await?;
            if ctx.json {
                return ctx.print_json(&raw);
            }
            let tokens: Vec<EnrollToken> = decode(&raw)?;
            if tokens.is_empty() {
                writeln!(ctx.out, "No enrollment tokens.")?;
                return Ok(());
            }
            let now = now_ms();
            let mut table = Table::new(&["ID", "NODE NAME", "TAGS", "CREATED", "EXPIRES", "USED"]);
            for t in &tokens {
                table.row(vec![
                    t.id.clone(),
                    or_dash(t.node_name.as_deref().unwrap_or("")),
                    or_dash(&t.tags.join(",")),
                    fmt_ago(t.created_at, now),
                    fmt_ago(t.expires_at, now),
                    fmt_ago_opt(t.used_at, now),
                ]);
            }
            table.write(ctx.out)?;
            Ok(())
        }
        TokenCommand::Delete { id } => {
            ctx.client.delete(&["nodes", "enroll-tokens", &id]).await?;
            if !ctx.json {
                writeln!(ctx.out, "Deleted enrollment token {id}.")?;
            }
            Ok(())
        }
    }
}
