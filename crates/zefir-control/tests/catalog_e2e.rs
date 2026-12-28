//! End to end: catalog templates and a Compose file instantiated through the HTTP API and the
//! embedded agent, with real images, Docker and a test Caddy. Each test checks
//! that the services become healthy and reachable with the generated secrets,
//! then deletes the project.
//!
//! These tests pull the templates' real images (hundreds of MB). Run them by
//! name, for example:
//! `cargo test -p zefir-control --test catalog_e2e -- --ignored catalog_redis`.
//! They create only `zefir-test-*` resources labeled `dev.zefir.test=true`
//! and remove them (containers, networks, volumes) at the end; the pulled
//! images stay in the local cache.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use zefir_adapters::caddy::CaddyGateway;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::migration::DockerHost;
use zefir_adapters::probe::NetworkProber;
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository, SqliteDeploymentRepository,
    SqliteDomainRepository, SqliteInstanceRepository, SqliteNodeRepository,
    SqliteProjectRepository, SqliteRegistryCredentialRepository, SqliteReleaseRepository,
    SqliteSecretRepository, SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_adapters::test_support::{CaddyHarness, TestScope, https_get};
use zefir_agent::node::NodeOps;
use zefir_agent::{DeployOptions, DeployPorts, Deployer, PullPolicy, ServiceManager};
use zefir_control::agent::InProcessAgent;
use zefir_control::app::{ControlOptions, ControlPlane, LocalAgent, NewToken, Repositories};
use zefir_control::http::router;
use zefir_domain::NodeName;
use zefir_domain::ports::{ContainerRuntime, Labels, NetworkSpec, ProxyGateway};

/// How long a whole template may take to deploy (pulls included).
const DEPLOY_TIMEOUT: Duration = Duration::from_secs(600);

/// A Control Plane with an embedded agent on real Docker, behind a test Caddy.
struct Stack {
    app: Arc<ControlPlane>,
    routes: axum::Router,
    token: String,
    caddy: CaddyHarness,
}

impl Stack {
    async fn start(scope: &TestScope) -> Self {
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
                // First starts initialize databases: give them time.
                readiness_timeout: Duration::from_secs(240),
                probe_interval: Duration::from_millis(500),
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
                registries: Arc::new(SqliteRegistryCredentialRepository::new(cp.clone())),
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
        Self {
            routes: router(app.clone()),
            app,
            token: token.to_string(),
            caddy,
        }
    }

    async fn api(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{uri}"))
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::CONTENT_TYPE, "application/json")
            .body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
            .unwrap();
        let response = self.routes.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    /// Instantiates `template` as project `project` and returns the response.
    async fn instantiate(&self, template: &str, body: Value) -> Value {
        let (status, created) = self
            .api(
                "POST",
                &format!("/templates/{template}/instantiate"),
                Some(body),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{created}");
        created
    }

    /// Waits until every service of `created` has a succeeded deployment.
    async fn wait_deployed(&self, created: &Value) {
        let project = created["project"]["name"].as_str().unwrap();
        let services: Vec<String> = created["deploy_order"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|level| level.as_array().unwrap().clone())
            .map(|s| s.as_str().unwrap().to_owned())
            .collect();
        let started = Instant::now();
        for service in services {
            loop {
                let (_, list) = self
                    .api(
                        "GET",
                        &format!("/projects/{project}/services/{service}/deployments?limit=1"),
                        None,
                    )
                    .await;
                match list[0]["status"].as_str() {
                    Some("succeeded") => break,
                    Some("failed") => panic!("{service} failed: {}", list[0]),
                    _ => {}
                }
                assert!(
                    started.elapsed() < DEPLOY_TIMEOUT,
                    "{service} not deployed in time: {list}"
                );
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }

    /// The generated secret `name`.
    fn secret(created: &Value, name: &str) -> String {
        created["secrets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == name)
            .and_then(|s| s["value"].as_str())
            .unwrap_or_else(|| panic!("no secret {name}: {created}"))
            .to_owned()
    }

    /// Deletes the project and checks its network is gone.
    async fn delete(&self, scope: &TestScope, project: &str) {
        let (status, _) = self
            .api("DELETE", &format!("/projects/{project}"), None)
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
        let network = format!("{}-p-{project}", scope.prefix);
        assert!(
            scope.docker.inspect_network(&network, None).await.is_err(),
            "{network} is removed with the project"
        );
        self.app.shutdown().await;
    }
}

/// The live container of `service` in `project`.
async fn container(scope: &TestScope, project: &str, service: &str) -> String {
    scope
        .runtime
        .list_containers(&Labels::new())
        .await
        .unwrap()
        .into_iter()
        .find(|c| {
            c.name.contains(&format!("{project}--{service}-"))
                && c.state == zefir_domain::ports::ContainerState::Running
        })
        .unwrap_or_else(|| panic!("no running {project}/{service}"))
        .name
}

/// Runs `cmd` in `container` and returns its exit code and output.
async fn exec(scope: &TestScope, container: &str, cmd: &[&str]) -> (i64, String) {
    let out = DockerHost::new(scope.docker.clone())
        .exec(container, cmd, None)
        .await
        .unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.code, text)
}

/// GETs `https://<host>/` through the test Caddy until `accept` holds.
async fn wait_for_site(caddy: &CaddyHarness, host: &str, accept: impl Fn(u16, &str) -> bool) {
    let started = Instant::now();
    let mut last = String::new();
    while started.elapsed() < Duration::from_secs(120) {
        match https_get(caddy.https_port, host).await {
            Ok((status, body)) if accept(status, &body) => return,
            outcome => last = format!("{outcome:?}"),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    panic!("https://{host} never answered as expected; last: {last}");
}

#[tokio::test]
#[ignore = "requires Docker and pulls postgres"]
async fn catalog_postgresql_accepts_the_generated_password() {
    TestScope::new()
        .run(async |scope| {
            let stack = Stack::start(scope).await;
            let project = scope.prefix.as_str();
            let created = stack
                .instantiate("postgresql", json!({ "project": project }))
                .await;
            stack.wait_deployed(&created).await;
            let password = Stack::secret(&created, "db_password");
            let db = container(scope, project, "db").await;

            // Through the project network, by service name (loopback is
            // trusted by the image's pg_hba.conf; the network needs the
            // password), with the generated password.
            let url = format!("postgresql://app:{password}@db:5432/app");
            let (code, out) = exec(scope, &db, &["psql", &url, "-tAc", "select 40 + 2"]).await;
            assert_eq!((code, out.trim()), (0, "42"), "{out}");
            let wrong = "postgresql://app:wrong@db:5432/app";
            let (code, _) = exec(scope, &db, &["psql", wrong, "-tAc", "select 1"]).await;
            assert_ne!(code, 0, "a wrong password is refused");

            // The connection metadata names the project secret with the URL.
            let (_, secrets) = stack
                .api("GET", &format!("/projects/{project}/secrets"), None)
                .await;
            assert_eq!(secrets[0]["key"], "DB_URL");
            stack.delete(scope, project).await;
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker and pulls redis"]
async fn catalog_redis_requires_the_generated_password() {
    TestScope::new()
        .run(async |scope| {
            let stack = Stack::start(scope).await;
            let project = scope.prefix.as_str();
            let created = stack
                .instantiate("redis", json!({ "project": project }))
                .await;
            stack.wait_deployed(&created).await;
            let password = Stack::secret(&created, "password");
            let redis = container(scope, project, "redis").await;

            let (_, out) = exec(scope, &redis, &["redis-cli", "ping"]).await;
            assert!(out.contains("NOAUTH"), "{out}");
            let (_, out) = exec(
                scope,
                &redis,
                &["redis-cli", "--no-auth-warning", "-a", &password, "ping"],
            )
            .await;
            assert_eq!(out.trim(), "PONG");
            // The image's entrypoint dropped root privileges.
            let (_, out) = exec(scope, &redis, &["stat", "-c", "%U", "/proc/1"]).await;
            assert_eq!(out.trim(), "redis", "the server runs unprivileged");
            stack.delete(scope, project).await;
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker and pulls mysql and wordpress"]
async fn catalog_wordpress_reaches_its_database_behind_caddy() {
    TestScope::new()
        .run(async |scope| {
            let stack = Stack::start(scope).await;
            let project = scope.prefix.as_str();
            let host = "wp.zefir.test";
            let created = stack
                .instantiate("wordpress", json!({ "project": project, "domain": host }))
                .await;
            assert_eq!(created["deploy_order"], json!([["db"], ["web"]]));
            stack.wait_deployed(&created).await;

            // WordPress connected to MySQL (otherwise it answers "Error
            // establishing a database connection") and serves its installer.
            wait_for_site(&stack.caddy, host, |status, body| {
                (status == 200 && body.contains("WordPress")) || status == 302
            })
            .await;
            let web = container(scope, project, "web").await;
            let (code, out) = exec(
                scope,
                &web,
                &[
                    "php",
                    "-r",
                    "$m = new mysqli(getenv('WORDPRESS_DB_HOST'), 'wordpress', getenv('WORDPRESS_DB_PASSWORD'), 'wordpress'); echo $m->connect_errno ? 'fail' : 'ok';",
                ],
            )
            .await;
            assert_eq!((code, out.trim()), (0, "ok"), "{out}");
            stack.delete(scope, project).await;
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker and pulls uptime-kuma"]
async fn catalog_uptime_kuma_is_served_on_its_domain() {
    TestScope::new()
        .run(async |scope| {
            let stack = Stack::start(scope).await;
            let project = scope.prefix.as_str();
            let host = "status.zefir.test";
            let created = stack
                .instantiate("uptime-kuma", json!({ "project": project, "domain": host }))
                .await;
            assert_eq!(created["secrets"], json!([]));
            stack.wait_deployed(&created).await;
            wait_for_site(&stack.caddy, host, |status, _| {
                status == 200 || status == 302
            })
            .await;
            stack.delete(scope, project).await;
        })
        .await;
}

/// Deploys the template named by `ZEFIR_CATALOG_TEMPLATE` (for checking a
/// new or updated template): every service must become healthy and a public
/// service must answer on its domain (any status below 500). Inputs get
/// `admin@example.com` (emails) or `zefir-test` (text).
///
/// `ZEFIR_CATALOG_TEMPLATE=n8n cargo test -p zefir-control --test catalog_e2e -- --ignored catalog_template_from_env`
#[tokio::test]
#[ignore = "requires Docker and ZEFIR_CATALOG_TEMPLATE"]
async fn catalog_template_from_env() {
    let Ok(id) = std::env::var("ZEFIR_CATALOG_TEMPLATE") else {
        eprintln!("ZEFIR_CATALOG_TEMPLATE is not set: nothing to check");
        return;
    };
    TestScope::new()
        .run(async |scope| {
            let stack = Stack::start(scope).await;
            let project = scope.prefix.as_str();
            let (status, template) = stack.api("GET", &format!("/templates/{id}"), None).await;
            assert_eq!(status, StatusCode::OK, "{template}");
            let host = format!("{id}.zefir.test");
            let inputs: serde_json::Map<String, Value> = template["inputs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| {
                    let value = if i["kind"] == "email" {
                        "admin@example.com"
                    } else {
                        "zefir-test"
                    };
                    (i["key"].as_str().unwrap().to_owned(), json!(value))
                })
                .collect();
            let mut body = json!({ "project": project, "inputs": inputs });
            if template["needs_domain"] == true {
                body["domain"] = json!(host);
            }
            let created = stack.instantiate(&id, body).await;
            stack.wait_deployed(&created).await;
            if template["needs_domain"] == true {
                wait_for_site(&stack.caddy, &host, |status, _| status < 500).await;
            }
            stack.delete(scope, project).await;
        })
        .await;
}

/// Without `depends_on`: the order comes from the hosts in the variables.
const COMPOSE: &str = "\
services:
  web:
    image: nginx:alpine
    restart: always
    ports: [\"18099:80\"]
    environment:
      WRITER_URL: http://writer
    volumes: [\"shared:/usr/share/nginx/html:ro\"]
  writer:
    image: postgres:18
    restart: always
    command: [sh, -c, 'psql \"$$DATABASE_URL\" -tAc \"select 40 + 2\" > /shared/index.html && exec sleep infinity']
    environment:
      DATABASE_URL: postgres://app:${DB_PASSWORD}@db/app
    # The image declares a volume there: unnamed, it would outlive the test.
    volumes: [\"shared:/shared\", \"unused:/var/lib/postgresql\"]
    stop_grace_period: 1s
  db:
    image: postgres:18
    restart: always
    environment:
      POSTGRES_USER: app
      POSTGRES_PASSWORD: ${DB_PASSWORD}
    volumes: [\"data:/var/lib/postgresql\"]
volumes:
  shared:
  unused:
  data:
";

#[tokio::test]
#[ignore = "requires Docker and pulls postgres and nginx"]
async fn compose_file_is_previewed_imported_and_served() {
    TestScope::new()
        .run(async |scope| {
            let stack = Stack::start(scope).await;
            let project = scope.prefix.as_str();
            let host = "compose.zefir.test";
            let mut body = json!({
                "project": project,
                "file": COMPOSE,
                "env": "DB_PASSWORD=s3cret-e2e\n",
                "services": { "web": { "domains": [host] } },
            });
            let (status, preview) = stack
                .api("POST", "/compose/preview", Some(body.clone()))
                .await;
            assert_eq!(status, StatusCode::OK, "{preview}");
            assert_eq!(
                preview["deploy_order"],
                json!([["db"], ["writer"], ["web"]])
            );
            body["digest"] = preview["digest"].clone();
            let (status, created) = stack.api("POST", "/compose/import", Some(body)).await;
            assert_eq!(status, StatusCode::CREATED, "{created}");
            assert!(!created.to_string().contains("s3cret-e2e"));
            stack.wait_deployed(&created).await;

            // The writer reached `db` by name with the sealed password, the web
            // server sees what it wrote in the shared volume, and Caddy serves it.
            wait_for_site(&stack.caddy, host, |status, body| {
                status == 200 && body.trim() == "42"
            })
            .await;
            let writer = container(scope, project, "writer").await;
            let wrong = "postgresql://app:wrong@db/app";
            let (code, _) = exec(scope, &writer, &["psql", wrong, "-tAc", "select 1"]).await;
            assert_ne!(code, 0, "a wrong password is refused");

            // No port of the file is open on the host.
            for service in ["web", "writer", "db"] {
                let name = container(scope, project, service).await;
                let details = scope.docker.inspect_container(&name, None).await.unwrap();
                let bindings = details.host_config.and_then(|c| c.port_bindings);
                assert!(bindings.unwrap_or_default().is_empty(), "{service}");
            }
            stack.delete(scope, project).await;
        })
        .await;
}
