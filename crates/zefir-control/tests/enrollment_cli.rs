//! `zefir-control node token create` and `node revoke`: the binary against a
//! temporary data directory and master key.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;
use zefir_adapters::sqlite::{self, Schema, SqliteEnrollTokenRepository, SqliteNodeRepository};
use zefir_control::tokens::hash_token;
use zefir_domain::ports::{AuditRepository as _, EnrollTokenRepository as _, NodeRepository as _};
use zefir_domain::{ActorKind, Node, NodeCertificate, NodeId, NodeName, Timestamp};

/// Runs `zefir-control --config <dir>/zefir.toml <args>` with no `ZEFIR_*`
/// variable from the environment.
fn run(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(env!("CARGO_BIN_EXE_zefir-control"));
    for (key, _) in std::env::vars() {
        if key.starts_with("ZEFIR_") {
            command.env_remove(key);
        }
    }
    command
        .env("ZEFIR_LOG", "info")
        .arg("--config")
        .arg(dir.join("zefir.toml"))
        .args(args)
        .output()
        .unwrap()
}

/// A data directory with a master key and a configuration; `grpc` adds
/// `[grpc] server_names`.
fn setup(grpc: bool) -> TempDir {
    let dir = TempDir::new().unwrap();
    let key = dir.path().join("master.key");
    let keygen = Command::new(env!("CARGO_BIN_EXE_zefir-control"))
        .args(["keygen", "--out"])
        .arg(&key)
        .output()
        .unwrap();
    assert!(keygen.status.success(), "{keygen:?}");
    let mut config = format!(
        "listen = \"127.0.0.1:0\"\ndata_dir = \"{}\"\nmaster_key_file = \"{}\"\n",
        dir.path().display(),
        key.display()
    );
    if grpc {
        config.push_str("[grpc]\nserver_names = [\"cp.example\"]\n");
    }
    std::fs::write(dir.path().join("zefir.toml"), config).unwrap();
    dir
}

/// `key: value` lines of stdout.
fn fields(output: &Output) -> BTreeMap<String, String> {
    String::from_utf8(output.stdout.clone())
        .unwrap()
        .lines()
        .filter_map(|line| line.split_once(": "))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

#[tokio::test]
async fn node_token_create_prints_the_token_once() {
    let dir = setup(true);
    let output = run(
        dir.path(),
        &[
            "node",
            "token",
            "create",
            "--name",
            "edge-1",
            "--tag",
            "prod",
            "--ttl-mins",
            "30",
        ],
    );
    assert!(output.status.success(), "{output:?}");
    let printed = fields(&output);
    let token = &printed["token"];
    assert!(token.starts_with("zfe_"), "{printed:?}");
    let ca = &printed["ca_sha256"];
    assert_eq!(ca.len(), 64);
    assert_eq!(printed["grpc_url"], "https://cp.example:8444");
    assert_eq!(
        printed["install"],
        format!("zefir-agent enroll --cp https://cp.example:8444 --token {token} --ca-sha256 {ca}")
    );
    // Logs never carry it.
    assert!(!String::from_utf8_lossy(&output.stderr).contains(token.as_str()));

    let pool = sqlite::open(&dir.path().join("cp.db"), Schema::Control, 1)
        .await
        .unwrap();
    let stored = SqliteEnrollTokenRepository::new(pool.clone())
        .find_by_hash(&hash_token(token))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        stored.node_name.as_ref().map(NodeName::as_str),
        Some("edge-1")
    );
    assert_eq!(
        stored
            .tags
            .iter()
            .map(zefir_domain::NodeTag::as_str)
            .collect::<Vec<_>>(),
        ["prod"]
    );
    assert_eq!(
        stored.expires_at.as_millis() - stored.created_at.as_millis(),
        30 * 60 * 1_000
    );
    assert_eq!(
        printed["expires_at"],
        stored.expires_at.as_millis().to_string()
    );
    let audit = zefir_adapters::sqlite::SqliteAuditRepository::new(pool.clone())
        .list(10, None)
        .await
        .unwrap();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0].action, "enroll_token.create");
    assert_eq!(audit[0].actor.kind, ActorKind::System);
    assert!(!audit[0].details.contains(token.as_str()));
    pool.close().await;

    // The CA is created once and kept.
    let again = run(dir.path(), &["node", "token", "create"]);
    assert!(again.status.success(), "{again:?}");
    assert_eq!(&fields(&again)["ca_sha256"], ca);
    assert_ne!(&fields(&again)["token"], token);

    // An invalid lifetime is refused before anything is printed.
    let invalid = run(dir.path(), &["node", "token", "create", "--ttl-mins", "0"]);
    assert!(!invalid.status.success());
    assert_eq!(String::from_utf8_lossy(&invalid.stdout), "");
}

#[tokio::test]
async fn node_token_create_needs_the_grpc_listener() {
    let dir = setup(false);
    let output = run(dir.path(), &["node", "token", "create"]);
    assert!(!output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("[grpc]"),
        "{output:?}"
    );
}

#[tokio::test]
async fn node_revoke_marks_the_node_revoked() {
    let dir = setup(false);
    // The database is created by any command.
    assert!(
        !run(dir.path(), &["node", "revoke", "--name", "edge-1"])
            .status
            .success()
    );
    let pool = sqlite::open(&dir.path().join("cp.db"), Schema::Control, 1)
        .await
        .unwrap();
    let nodes = SqliteNodeRepository::new(pool.clone());
    let node = Node {
        id: NodeId::generate(),
        name: NodeName::new("edge-1").unwrap(),
        tags: std::collections::BTreeSet::new(),
        created_at: Timestamp::EPOCH,
    };
    nodes
        .insert_with_certificate(
            &node,
            &NodeCertificate {
                fingerprint: "ab".repeat(32),
                not_after: Timestamp::from_millis(i64::MAX / 2),
            },
        )
        .await
        .unwrap();

    let output = run(dir.path(), &["node", "revoke", "--name", "edge-1"]);
    assert!(output.status.success(), "{output:?}");
    assert!(
        nodes
            .get(node.id)
            .await
            .unwrap()
            .unwrap()
            .status
            .is_revoked()
    );
    pool.close().await;
}
