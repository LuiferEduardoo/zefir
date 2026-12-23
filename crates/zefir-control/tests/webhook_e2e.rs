//! End-to-end: a signed webhook, through the HTTP API and the embedded agent, deploys
//! a container behind real Caddy.
//!
//! Run with `cargo test -p zefir-control -- --ignored`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use zefir_adapters::caddy::CaddyGateway;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::probe::NetworkProber;
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository, SqliteDeploymentRepository,
    SqliteDomainRepository, SqliteInstanceRepository, SqliteNodeRepository,
    SqliteProjectRepository, SqliteReleaseRepository, SqliteSecretRepository,
    SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_adapters::test_support::{TestScope, WHOAMI, wait_for_https};
use zefir_agent::node::NodeOps;
use zefir_agent::{DeployOptions, DeployPorts, Deployer, PullPolicy, ServiceManager};
use zefir_control::agent::InProcessAgent;
use zefir_control::app::{ControlOptions, ControlPlane, LocalAgent, NewToken, Repositories};
use zefir_control::http::router;
use zefir_control::webhook::sign;
use zefir_domain::NodeName;
use zefir_domain::ports::{Clock, ContainerRuntime, Labels, NetworkSpec, ProxyGateway};

const HOST: &str = "hook.zefir.test";

async fn call(app: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn api(token: &str, method: &str, uri: &str, body: Option<Value>) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(format!("/api/v1{uri}"))
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
        .unwrap()
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn signed_webhook_deploys_behind_caddy() {
    TestScope::new()
        .run(async |scope| {
            let image = scope.tag_image(WHOAMI, "hook", "v1").await;
            let edge = scope.naming.edge_network();
            scope
                .runtime
                .ensure_network(&NetworkSpec {
                    name: edge.clone(),
                    internal: false,
                    labels: Labels::new(),
                })
                .await
                .unwrap();
            let caddy = scope.start_caddy(&edge).await;
            let gateway = CaddyGateway::new(caddy.gateway_config(&scope.naming)).unwrap();
            gateway.bootstrap().await.unwrap();

            let cp = sqlite::open_in_memory(Schema::Control).await.unwrap();
            let agent_db = sqlite::open_in_memory(Schema::Agent).await.unwrap();
            let key = MasterKey::generate().unwrap();
            let manager = ServiceManager::new(
                Arc::new(scope.runtime.clone()),
                Arc::new(gateway),
                Arc::new(SqliteInstanceRepository::new(agent_db)),
                scope.naming.clone(),
            );
            let deployer = Deployer::new(
                manager.clone(),
                DeployPorts {
                    prober: Arc::new(NetworkProber::new().unwrap()),
                    cipher: Arc::new(XChaChaCipher::new(key.clone())),
                    releases: Arc::new(SqliteReleaseRepository::new(cp.clone())),
                    deployments: Arc::new(SqliteDeploymentRepository::new(cp.clone())),
                    clock: Arc::new(SystemClock),
                },
                DeployOptions {
                    pull_policy: PullPolicy::IfMissing,
                    readiness_timeout: Duration::from_secs(30),
                    probe_interval: Duration::from_millis(200),
                    drain_delay: Duration::from_millis(200),
                    retained_releases: 5,
                },
            );
            let app = Arc::new(ControlPlane::new(
                Repositories {
                    projects: Arc::new(SqliteProjectRepository::new(cp.clone())),
                    services: Arc::new(SqliteServiceRepository::new(cp.clone())),
                    domains: Arc::new(SqliteDomainRepository::new(cp.clone())),
                    secrets: Arc::new(SqliteSecretRepository::new(cp.clone())),
                    registries: Arc::new(
                        zefir_adapters::sqlite::SqliteRegistryCredentialRepository::new(cp.clone()),
                    ),
                    releases: Arc::new(SqliteReleaseRepository::new(cp.clone())),
                    deployments: Arc::new(SqliteDeploymentRepository::new(cp.clone())),
                    tokens: Arc::new(SqliteApiTokenRepository::new(cp.clone())),
                    webhooks: Arc::new(SqliteWebhookRepository::new(cp.clone())),
                    users: Arc::new(SqliteUserRepository::new(cp.clone())),
                    sessions: Arc::new(SqliteSessionRepository::new(cp.clone())),
                    audit: Arc::new(SqliteAuditRepository::new(cp.clone())),
                    nodes: Arc::new(SqliteNodeRepository::new(cp)),
                },
                Arc::new(XChaChaCipher::new(key)),
                Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
                Arc::new(SystemClock),
                ControlOptions::default(),
            ));
            app.start_fleet(Some(LocalAgent {
                name: NodeName::new("local").unwrap(),
                agent: Arc::new(InProcessAgent::new(NodeOps::new(deployer, manager))),
            }))
            .await
            .unwrap();
            let (_, token) = app.create_token(NewToken::admin("e2e")).await.unwrap();
            let routes = router(app.clone());

            let (status, _) = call(
                &routes,
                api(&token, "POST", "/projects", Some(json!({ "name": "shop" }))),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED);
            let (status, body) = call(
                &routes,
                api(
                    &token,
                    "POST",
                    "/projects/shop/services",
                    Some(json!({
                        "name": "api",
                        "image": image.as_str(),
                        "port": 80,
                        "env": { "WHOAMI_NAME": "hooked" },
                        "secrets": ["API_KEY"],
                        "probe": { "kind": "http", "path": "/health" },
                        "domains": [HOST],
                    })),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::CREATED, "{body}");
            let (status, _) = call(
                &routes,
                api(
                    &token,
                    "PUT",
                    "/projects/shop/services/api/secrets/API_KEY",
                    Some(json!({ "value": "s3cr3t-value" })),
                ),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
            let (_, body) = call(
                &routes,
                api(
                    &token,
                    "POST",
                    "/projects/shop/services/api/webhook-secret",
                    None,
                ),
            )
            .await;
            let secret = body["secret"].as_str().unwrap().to_owned();

            let payload = json!({ "image": image.as_str() }).to_string();
            let ts = SystemClock.now().as_millis() / 1_000;
            let (status, body) = call(
                &routes,
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/hooks/deploy/shop/api")
                    .header("X-Zefir-Timestamp", ts.to_string())
                    .header(
                        "X-Zefir-Signature",
                        sign(secret.as_bytes(), ts, payload.as_bytes()),
                    )
                    .body(Body::from(payload))
                    .unwrap(),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{body}");
            let id = body["deployment_id"].as_str().unwrap().to_owned();

            app.shutdown().await;
            let (_, deployment) = call(
                &routes,
                api(&token, "GET", &format!("/deployments/{id}"), None),
            )
            .await;
            assert_eq!(deployment["status"], "succeeded", "{deployment}");
            let (_, body) = wait_for_https(caddy.https_port, HOST, |s, b| {
                s == 200 && b.contains("Name: hooked")
            })
            .await;
            assert!(body.contains("Name: hooked"));

            // The secret reached the container environment, decrypted.
            let live = scope
                .runtime
                .list_containers(&Labels::new())
                .await
                .unwrap()
                .into_iter()
                .find(|c| c.name.contains("shop--api-"))
                .unwrap();
            let raw = scope
                .docker
                .inspect_container(&live.name, None)
                .await
                .unwrap();
            let env = raw.config.unwrap().env.unwrap();
            assert!(env.contains(&"API_KEY=s3cr3t-value".to_owned()), "{env:?}");

            let (status, _) = call(&routes, api(&token, "DELETE", "/projects/shop", None)).await;
            assert_eq!(status, StatusCode::NO_CONTENT);
        })
        .await;
}
