//! The migration's Control Plane adapter against an in-process mock of the
//! API, and `zefir migrate` without a backup or a confirmation. No Docker:
//! nothing here contacts the daemon.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod support;

use std::num::NonZeroU16;

use clap::Parser as _;
use serde_json::json;
use support::{Mock, Reply};
use zefir_cli::Cli;
use zefir_cli::install::options::Mode;
use zefir_cli::migrate::api::{ApiConfig, HttpControlPlane};
use zefir_cli::migrate::ports::{ControlPlane, ImportSpec};
use zefir_domain::{
    EnvKey, Exposure, Hostname, ProjectName, RegistryAuth, RegistryHost, SecretValue, ServiceName,
    Volume,
};

const TOKEN: &str = "zft_admin_token_for_tests";

fn spec() -> ImportSpec {
    ImportSpec {
        project: ProjectName::new("shop").unwrap(),
        service: ServiceName::new("api").unwrap(),
        image: "acme/api:1".into(),
        exposure: Exposure::Public {
            port: NonZeroU16::new(3000).unwrap(),
        },
        env: vec![(EnvKey::new("RUST_LOG").unwrap(), "info".into())],
        secrets: vec![(
            EnvKey::new("DATABASE_URL").unwrap(),
            "postgres://u:pw@db/x".into(),
        )],
        volumes: vec![Volume {
            source: "pgdata".parse().unwrap(),
            target: "/data".parse().unwrap(),
            read_only: false,
        }],
        stop_first: true,
        domains: vec![Hostname::new("shop.example.com").unwrap()],
    }
}

#[tokio::test]
async fn an_agent_imports_deploys_and_routes_through_the_api() {
    let mock = Mock::new();
    mock.on("GET", "/auth/session", vec![Reply::json(200, &json!({ "kind": "token" }))])
        .on("POST", "/projects", vec![Reply::error(409, "project exists")])
        .on("POST", "/projects/shop/services", vec![Reply::json(201, &json!({}))])
        .on(
            "PUT",
            "/projects/shop/services/api/secrets/DATABASE_URL",
            vec![Reply::json(200, &json!({}))],
        )
        .on(
            "POST",
            "/projects/shop/services/api/deployments",
            vec![Reply::json(202, &json!({ "deployment_id": "d1", "status": "queued" }))],
        )
        .on(
            "GET",
            "/deployments/d1",
            vec![
                Reply::json(200, &json!({ "id": "d1", "release_id": "r1", "status": "probing", "trigger": "manual", "started_at": 1 })),
                Reply::json(200, &json!({ "id": "d1", "release_id": "r1", "status": "succeeded", "trigger": "manual", "started_at": 1, "finished_at": 2 })),
            ],
        )
        .on("PUT", "/projects/shop/services/api", vec![Reply::json(200, &json!({}))])
        .on(
            "GET",
            "/projects/shop/services/api",
            vec![Reply::json(200, &json!({
                "id": "s1", "project_id": "p1", "name": "api", "image": "acme/api:1",
                "tier": "normal", "port": 3000, "stop_grace_secs": 20, "desired_state": "running",
                "created_at": 1, "updated_at": 1,
                "instances": [{ "node": "edge-1", "state": "running", "health": "healthy" }]
            }))],
        )
        .on("DELETE", "/projects/shop/services/api", vec![Reply::error(404, "gone")]);
    let url = mock.start().await;
    let dir = tempfile::tempdir().unwrap();
    let agent_config = dir.path().join("agent.toml");
    std::fs::write(&agent_config, "node_name = \"edge-1\"\n").unwrap();
    let api = HttpControlPlane::new(ApiConfig {
        mode: Mode::Agent,
        data_dir: dir.path().to_owned(),
        url: Some(url),
        token: Some(TOKEN.into()),
        agent_config,
    });
    let spec = spec();
    api.check().await.unwrap();
    api.connect().await.unwrap();
    api.ensure_project(&spec.project).await.unwrap();
    api.create_service(&spec).await.unwrap();
    api.set_secrets(&spec).await.unwrap();
    api.deploy(&spec).await.unwrap();
    api.route_domains(&spec).await.unwrap();
    assert!(api.runs(&spec.project, &spec.service).await.unwrap());
    api.delete_service(&spec.project, &spec.service)
        .await
        .unwrap();

    for request in mock.requests() {
        assert_eq!(
            request.authorization.as_deref(),
            Some(&*format!("Bearer {TOKEN}"))
        );
    }
    let created = mock.requests_to("POST", "/projects/shop/services")[0].json();
    assert_eq!(
        created,
        json!({
            "name": "api", "image": "acme/api:1", "port": 3000,
            "env": { "RUST_LOG": "info" }, "secrets": ["DATABASE_URL"],
            "volumes": [{ "source": "pgdata", "target": "/data", "read_only": false }],
            "deploy_strategy": "stop-first", "domains": [], "placement": "node:edge-1"
        }),
        "created without its domains, placed on this node"
    );
    assert!(
        !mock.requests_to("POST", "/projects/shop/services")[0]
            .body
            .contains("postgres://")
    );
    let secret =
        mock.requests_to("PUT", "/projects/shop/services/api/secrets/DATABASE_URL")[0].json();
    assert_eq!(secret, json!({ "value": "postgres://u:pw@db/x" }));
    let routed = mock.requests_to("PUT", "/projects/shop/services/api")[0].json();
    assert_eq!(routed["domains"], json!(["shop.example.com"]));
    assert_eq!(mock.requests_to("GET", "/deployments/d1").len(), 2);
}

#[tokio::test]
async fn an_existing_service_is_never_overwritten_and_failed_deploys_say_why() {
    let mock = Mock::new();
    mock.on("GET", "/auth/session", vec![Reply::json(200, &json!({}))])
        .on("POST", "/projects/shop/services", vec![Reply::error(409, "exists")])
        .on(
            "POST",
            "/projects/shop/services/api/deployments",
            vec![Reply::json(202, &json!({ "deployment_id": "d2", "status": "queued" }))],
        )
        .on(
            "GET",
            "/deployments/d2",
            vec![Reply::json(200, &json!({ "id": "d2", "release_id": "r", "status": "failed", "trigger": "manual", "started_at": 1, "error": "candidate not ready" }))],
        );
    let url = mock.start().await;
    let dir = tempfile::tempdir().unwrap();
    let agent_config = dir.path().join("agent.toml");
    std::fs::write(&agent_config, "node_name = \"edge-1\"\n").unwrap();
    let api = HttpControlPlane::new(ApiConfig {
        mode: Mode::Agent,
        data_dir: dir.path().to_owned(),
        url: Some(url),
        token: Some(TOKEN.into()),
        agent_config,
    });
    api.connect().await.unwrap();
    let err = api.create_service(&spec()).await.unwrap_err();
    assert!(err.0.contains("never overwritten"), "{err}");
    let err = api.deploy(&spec()).await.unwrap_err();
    assert!(err.0.contains("candidate not ready"), "{err}");
}

#[tokio::test]
async fn a_bad_token_or_a_missing_node_name_is_refused() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/auth/session",
        vec![Reply::error(401, "invalid token")],
    );
    let url = mock.start().await;
    let dir = tempfile::tempdir().unwrap();
    let api = HttpControlPlane::new(ApiConfig {
        mode: Mode::Agent,
        data_dir: dir.path().to_owned(),
        url: Some(url.clone()),
        token: Some(TOKEN.into()),
        agent_config: dir.path().join("agent.toml"),
    });
    assert!(api.connect().await.unwrap_err().0.contains("API token"));
    mock.on("GET", "/auth/session", vec![Reply::json(200, &json!({}))]);
    let err = api.connect().await.unwrap_err();
    assert!(err.0.contains("names no node"), "{err}");
}

async fn zefir(argv: &[&str]) -> (Result<(), zefir_cli::CliError>, String) {
    let cli = Cli::try_parse_from(argv).unwrap();
    let mut out = Vec::new();
    let mut err = Vec::new();
    let result = zefir_cli::run(cli, &mut out, &mut err).await;
    (result, String::from_utf8(out).unwrap())
}

#[tokio::test]
async fn migrate_commands_need_a_backup_and_a_confirmation() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().to_str().unwrap();
    let (result, _) = zefir(&["zefir", "migrate", "rollback", "--data-dir", data_dir]).await;
    let err = result.unwrap_err().to_string();
    assert!(err.contains("no migration backup found"), "{err}");

    let backup = dir.path().join("migration/20261223T042640Z");
    std::fs::create_dir_all(&backup).unwrap();
    std::fs::write(
        backup.join("manifest.json"),
        json!({
            "version": 1,
            "started_at": "20261223T042640Z",
            "edge_started": true,
            "services": [{
                "container": "shop", "project": "imported", "service": "shop",
                "state": "migrated", "created": true, "stopped": true,
                "restart_policy": "unless-stopped"
            }]
        })
        .to_string(),
    )
    .unwrap();
    // The test's stdin is not a terminal: without --yes nothing changes.
    let (result, out) = zefir(&["zefir", "migrate", "rollback", "--data-dir", data_dir]).await;
    let err = result.unwrap_err().to_string();
    assert!(err.contains("pass --yes"), "{err}");
    assert!(
        out.contains("delete the Zefir service imported/shop (its volumes stay)"),
        "{out}"
    );
    assert!(out.contains("start container `shop` again"), "{out}");
    let (result, out) = zefir(&[
        "zefir",
        "migrate",
        "finalize",
        "--backup",
        backup.to_str().unwrap(),
    ])
    .await;
    assert!(result.unwrap_err().to_string().contains("pass --yes"));
    assert!(out.contains("remove the old containers shop"), "{out}");
    let manifest = std::fs::read_to_string(backup.join("manifest.json")).unwrap();
    assert!(
        manifest.contains("\"created\":true"),
        "unchanged: {manifest}"
    );
}

#[tokio::test]
async fn registry_credentials_go_through_the_api() {
    let mock = Mock::new();
    mock.on(
        "GET",
        "/auth/session",
        vec![Reply::json(200, &json!({ "kind": "token" }))],
    )
    .on(
        "GET",
        "/registries",
        vec![Reply::json(
            200,
            &json!([{ "host": "ghcr.io", "username": "x", "created_at": 1, "updated_at": 1 }]),
        )],
    )
    .on(
        "PUT",
        "/registries/docker.io",
        vec![Reply::json(200, &json!({}))],
    );
    let url = mock.start().await;
    let dir = tempfile::tempdir().unwrap();
    let agent_config = dir.path().join("agent.toml");
    std::fs::write(&agent_config, "node_name = \"edge-1\"\n").unwrap();
    let api = HttpControlPlane::new(ApiConfig {
        mode: Mode::Agent,
        data_dir: dir.path().to_owned(),
        url: Some(url),
        token: Some(TOKEN.into()),
        agent_config,
    });
    api.connect().await.unwrap();
    assert_eq!(
        api.registry_hosts().await.unwrap(),
        [RegistryHost::new("ghcr.io").unwrap()]
    );
    api.add_registry(&RegistryAuth {
        host: RegistryHost::docker_hub(),
        username: "hubuser".into(),
        password: SecretValue::new("dckr_pat"),
    })
    .await
    .unwrap();
    let put = &mock.requests_to("PUT", "/registries/docker.io")[0];
    assert_eq!(
        put.json(),
        json!({ "username": "hubuser", "password": "dckr_pat" })
    );
    assert_eq!(
        put.authorization.as_deref(),
        Some(&*format!("Bearer {TOKEN}"))
    );
}
