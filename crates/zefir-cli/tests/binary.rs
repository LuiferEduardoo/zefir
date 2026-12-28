//! The `zefir` binary itself: help, exit codes, error hints, and reading secret
//! values from standard input.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use assert_cmd::Command;
use predicates::prelude::*;
use serde_json::json;
use support::{Mock, Reply};

/// The binary with a clean environment: no inherited `ZEFIR_*` variables and a
/// private `HOME`.
fn zefir(home: &std::path::Path) -> Command {
    let mut cmd = assert_cmd::cargo::cargo_bin_cmd!("zefir");
    for var in [
        "ZEFIR_URL",
        "ZEFIR_TOKEN",
        "ZEFIR_PROFILE",
        "ZEFIR_CLI_CONFIG",
        "ZEFIR_ENROLL_TOKEN",
        "XDG_CONFIG_HOME",
    ] {
        cmd.env_remove(var);
    }
    cmd.env("HOME", home);
    cmd
}

#[test]
fn help_lists_the_commands() {
    let home = tempfile::tempdir().unwrap();
    zefir(home.path()).arg("--help").assert().success().stdout(
        predicate::str::contains("deploy")
            .and(predicate::str::contains("rollback"))
            .and(predicate::str::contains("logs"))
            .and(predicate::str::contains("secrets"))
            .and(predicate::str::contains("registries"))
            .and(predicate::str::contains("backups"))
            .and(predicate::str::contains("shedding"))
            .and(predicate::str::contains("nodes")),
    );
    zefir(home.path())
        .arg("--version")
        .assert()
        .success()
        .stdout(predicate::str::starts_with("zefir "));
}

#[test]
fn bad_arguments_exit_with_a_usage_error() {
    let home = tempfile::tempdir().unwrap();
    zefir(home.path())
        .args(["deploy", "not-a-target"])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("expected <project>/<service>"));
}

/// Invalid `zefir install` values are refused before the host is even
/// inspected (nothing here reads Docker or changes anything).
#[test]
fn install_refuses_missing_or_invalid_values_first() {
    let home = tempfile::tempdir().unwrap();
    zefir(home.path())
        .arg("install")
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "--mode all-in-one|agent is required",
        ));
    zefir(home.path())
        .args([
            "install",
            "--mode",
            "agent",
            "--cp",
            "http://cp:8444",
            "--yes",
        ])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("--cp: must be https://"));
    zefir(home.path())
        .args([
            "install",
            "--mode",
            "all-in-one",
            "--no-domain",
            "--nginx-port",
            "443",
            "--no-tui",
        ])
        .assert()
        .code(1)
        .stderr(predicate::str::contains("--nginx-port"));
    // All-in-one needs a domain (or --no-domain), and not both.
    zefir(home.path())
        .args(["install", "--mode", "all-in-one", "--no-tui"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "--domain: the dashboard is published",
        ));
    zefir(home.path())
        .args([
            "install",
            "--mode",
            "all-in-one",
            "--domain",
            "cp.example.com",
            "--no-domain",
        ])
        .assert()
        .code(2)
        .stderr(predicate::str::contains("cannot be used with"));
    zefir(home.path())
        .args(["install", "--help"])
        .assert()
        .success()
        .stdout(
            predicate::str::contains("ZEFIR_ENROLL_TOKEN")
                .and(predicate::str::contains("--migrate"))
                .and(predicate::str::contains("--no-domain"))
                .and(predicate::str::contains("--skip-dns-check")),
        );
}

#[test]
fn a_missing_configuration_explains_how_to_log_in() {
    let home = tempfile::tempdir().unwrap();
    zefir(home.path()).arg("ps").assert().code(1).stderr(
        predicate::str::contains("error: no server URL for profile \"default\"")
            .and(predicate::str::contains("hint: run `zefir login --url")),
    );
    // `config path` works without a configuration and points into HOME.
    zefir(home.path())
        .args(["config", "path"])
        .assert()
        .success()
        .stdout(predicate::str::ends_with(".config/zefir/config.toml\n"));
}

#[test]
fn an_unreachable_server_is_reported() {
    let home = tempfile::tempdir().unwrap();
    // Port 9 (discard) on localhost: nothing listens there.
    zefir(home.path())
        .args(["--url", "http://127.0.0.1:9", "--token", "zft_x", "ps"])
        .assert()
        .code(1)
        .stderr(predicate::str::contains(
            "error: cannot reach http://127.0.0.1:9/api/v1/projects",
        ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_set_reads_the_value_from_stdin_and_never_prints_it() {
    let mock = Mock::new();
    mock.on(
        "PUT",
        "/projects/shop/services/api/secrets/DATABASE_URL",
        vec![Reply::json(
            200,
            &json!({ "key": "DATABASE_URL", "scope": "service", "value": "********",
                     "created_at": 0, "updated_at": 0 }),
        )],
    );
    let url = mock.start().await;
    let home = tempfile::tempdir().unwrap();

    let assert = tokio::task::spawn_blocking({
        let home = home.path().to_owned();
        let url = url.clone();
        move || {
            zefir(&home)
                .env("ZEFIR_URL", &url)
                .env("ZEFIR_TOKEN", "zft_from_env")
                .args(["secrets", "set", "shop/api", "DATABASE_URL"])
                .write_stdin("postgres://user:s3cret@db/shop\n")
                .assert()
        }
    })
    .await
    .unwrap();
    assert
        .success()
        .stdout(predicate::str::contains("Set DATABASE_URL in shop/api"))
        .stdout(predicate::str::contains("s3cret").not())
        .stderr(predicate::str::contains("s3cret").not());

    let put = &mock.requests_to("PUT", "/projects/shop/services/api/secrets/DATABASE_URL")[0];
    assert_eq!(
        put.json(),
        json!({ "value": "postgres://user:s3cret@db/shop" })
    );
    assert_eq!(put.authorization.as_deref(), Some("Bearer zft_from_env"));

    // An empty value is refused before any request.
    let assert = tokio::task::spawn_blocking({
        let home = home.path().to_owned();
        move || {
            zefir(&home)
                .env("ZEFIR_URL", &url)
                .args(["secrets", "set", "shop", "EMPTY", "--stdin"])
                .write_stdin("\n")
                .assert()
        }
    })
    .await
    .unwrap();
    assert
        .code(1)
        .stderr(predicate::str::contains("the value of EMPTY is empty"));
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn registries_add_reads_the_password_from_stdin_and_never_prints_it() {
    let mock = Mock::new();
    mock.on(
        "PUT",
        "/registries/ghcr.io",
        vec![Reply::json(
            200,
            &json!({ "host": "ghcr.io", "username": "acme-bot",
                     "created_at": 0, "updated_at": 0 }),
        )],
    );
    let url = mock.start().await;
    let home = tempfile::tempdir().unwrap();

    let assert = tokio::task::spawn_blocking({
        let home = home.path().to_owned();
        let url = url.clone();
        move || {
            zefir(&home)
                .env("ZEFIR_URL", &url)
                .env("ZEFIR_TOKEN", "zft_from_env")
                .args([
                    "registries",
                    "add",
                    "ghcr.io",
                    "--username",
                    "acme-bot",
                    "--password-stdin",
                ])
                .write_stdin("ghp_cli-canary\n")
                .assert()
        }
    })
    .await
    .unwrap();
    assert
        .success()
        .stdout(predicate::str::contains(
            "Saved the credential of ghcr.io for acme-bot",
        ))
        .stdout(predicate::str::contains("ghp_cli-canary").not())
        .stderr(predicate::str::contains("ghp_cli-canary").not());
    let put = &mock.requests_to("PUT", "/registries/ghcr.io")[0];
    assert_eq!(
        put.json(),
        json!({ "username": "acme-bot", "password": "ghp_cli-canary" })
    );

    // An empty password is refused before any request.
    let assert = tokio::task::spawn_blocking({
        let home = home.path().to_owned();
        move || {
            zefir(&home)
                .env("ZEFIR_URL", &url)
                .args(["registries", "add", "ghcr.io", "-u", "acme-bot"])
                .write_stdin("\n")
                .assert()
        }
    })
    .await
    .unwrap();
    assert.code(1).stderr(predicate::str::contains(
        "the password for ghcr.io is empty",
    ));
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn backup_destinations_read_the_secret_from_stdin_and_never_print_it() {
    let mock = Mock::new();
    mock.on(
        "POST",
        "/backup-destinations",
        vec![Reply::json(
            201,
            &json!({ "id": "d1", "name": "offsite", "endpoint": "https://s3.example.com",
                     "region": "auto", "bucket": "dumps", "prefix": null,
                     "access_key_id": "AK", "addressing": "path" }),
        )],
    );
    let url = mock.start().await;
    let home = tempfile::tempdir().unwrap();
    let add = |stdin: &'static str| {
        let home = home.path().to_owned();
        let url = url.clone();
        tokio::task::spawn_blocking(move || {
            zefir(&home)
                .env("ZEFIR_URL", &url)
                .args(["backups", "destinations", "add", "offsite"])
                .args(["--endpoint", "https://s3.example.com"])
                .args(["--bucket", "dumps", "--access-key-id", "AK"])
                .write_stdin(stdin)
                .assert()
        })
    };

    add("s3-canary\n")
        .await
        .unwrap()
        .success()
        .stdout(predicate::str::contains("Added destination offsite"))
        .stdout(predicate::str::contains("s3-canary").not())
        .stderr(predicate::str::contains("s3-canary").not());
    assert_eq!(
        mock.requests_to("POST", "/backup-destinations")[0].json(),
        json!({ "name": "offsite", "endpoint": "https://s3.example.com", "region": "auto",
                "bucket": "dumps", "prefix": null, "access_key_id": "AK",
                "secret_access_key": "s3-canary", "addressing": "path" })
    );

    // An empty secret is refused before any request.
    add("\n")
        .await
        .unwrap()
        .code(1)
        .stderr(predicate::str::contains("the secret access key is empty"));
    assert_eq!(mock.requests().len(), 1);
}

#[tokio::test]
async fn a_restore_without_a_terminal_needs_its_confirmation() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/backups/b1",
        vec![Reply::json(
            200,
            &json!({ "id": "b1", "kind": "manual", "project": "shop", "service": "db",
                     "destination": "local", "status": "succeeded", "created_at": 0 }),
        )],
    );
    let url = mock.start().await;
    let home = tempfile::tempdir().unwrap();
    let assert = tokio::task::spawn_blocking({
        let home = home.path().to_owned();
        move || {
            zefir(&home)
                .env("ZEFIR_URL", &url)
                .args(["backups", "restore", "b1"])
                // Typed text only counts on a terminal.
                .write_stdin("shop/db\n")
                .assert()
        }
    })
    .await
    .unwrap();
    assert
        .code(1)
        .stderr(predicate::str::contains("--confirm shop/db"));
    assert!(mock.requests_to("POST", "/backups/b1/restore").is_empty());
}
