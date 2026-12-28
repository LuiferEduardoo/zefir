//! End to end: a database backed up, changed and restored through the HTTP API
//! and the embedded agent, with real Docker and a test Caddy.
//!
//! `crates/zefir-agent/tests/backup_e2e.rs` covers every engine and failure;
//! this test covers the whole path of an all-in-one server. Run it with
//! `cargo test -p zefir-control --test backup_e2e -- --ignored`. It creates only
//! `zefir-test-*` resources labeled `dev.zefir.test=true` and removes them.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;
use zefir_adapters::backup::NodeBackupStores;
use zefir_adapters::caddy::CaddyGateway;
use zefir_adapters::clock::SystemClock;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::migration::DockerHost;
use zefir_adapters::probe::NetworkProber;
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository,
    SqliteBackupDestinationRepository, SqliteBackupJobRepository, SqliteBackupPolicyRepository,
    SqliteBackupRepository, SqliteDeploymentRepository, SqliteDomainRepository,
    SqliteInstanceRepository, SqliteNodeRepository, SqliteProjectRepository,
    SqliteRegistryCredentialRepository, SqliteReleaseRepository, SqliteSecretRepository,
    SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_adapters::test_support::{CaddyHarness, TestScope};
use zefir_agent::backup::{BackupPorts as AgentBackupPorts, BackupRunner};
use zefir_agent::node::NodeOps;
use zefir_agent::{DeployOptions, DeployPorts, Deployer, PullPolicy, ServiceManager};
use zefir_control::agent::InProcessAgent;
use zefir_control::app::{
    ControlOptions, ControlPlane, LocalAgent, NewToken, Repositories, RepositoryWorkloads,
};
use zefir_control::backups::{BackupPorts, BackupSink, LocalBackupReporter};
use zefir_control::http::router;
use zefir_domain::NodeName;
use zefir_domain::ports::{ContainerRuntime, Labels, NetworkSpec, ProxyGateway};

const TIMEOUT: Duration = Duration::from_mins(5);

/// A Control Plane with an embedded agent on real Docker, behind a test Caddy.
struct Stack {
    app: Arc<ControlPlane>,
    routes: axum::Router,
    token: String,
    stop: CancellationToken,
    _caddy: CaddyHarness,
}

impl Stack {
    async fn start(scope: &TestScope, dir: &Path) -> Self {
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

        // On disk: a cancelled request may close a connection, and an in-memory
        // database is lost with it.
        let cp = sqlite::open(&dir.join("cp.db"), Schema::Control, 4)
            .await
            .unwrap();
        let agent_db = sqlite::open(&dir.join("agent.db"), Schema::Agent, 4)
            .await
            .unwrap();
        let key = MasterKey::generate().unwrap();
        let manager = ServiceManager::new(
            Arc::new(scope.runtime.clone()),
            Arc::new(gateway),
            Arc::new(SqliteInstanceRepository::new(agent_db.clone())),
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
        let local = NodeName::new("local").unwrap();
        let repositories = Repositories {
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
            nodes: Arc::new(SqliteNodeRepository::new(cp.clone())),
        };
        let ports = BackupPorts {
            destinations: Arc::new(SqliteBackupDestinationRepository::new(cp.clone())),
            policies: Arc::new(SqliteBackupPolicyRepository::new(cp.clone())),
            records: Arc::new(SqliteBackupRepository::new(cp)),
        };
        let sink = BackupSink::new(ports.clone(), None, Arc::new(SystemClock));
        let backups = Arc::new(BackupRunner::new(
            manager.clone(),
            AgentBackupPorts {
                exec: Arc::new(scope.runtime.clone()),
                stores: Arc::new(NodeBackupStores::new(dir.join("backups"))),
                jobs: Arc::new(SqliteBackupJobRepository::new(agent_db)),
                reporter: Arc::new(LocalBackupReporter::new(sink.clone(), local.clone())),
                cipher: Arc::new(XChaChaCipher::new(key.clone())),
                workloads: Arc::new(RepositoryWorkloads::new(repositories.clone())),
                clock: Arc::new(SystemClock),
            },
        ));
        let stop = CancellationToken::new();
        tokio::spawn(Arc::clone(&backups).run(stop.clone()));
        let app = Arc::new(
            ControlPlane::new(
                repositories,
                Arc::new(XChaChaCipher::new(key)),
                Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
                Arc::new(SystemClock),
                ControlOptions::default(),
            )
            .with_backups(ports, sink),
        );
        app.start_fleet(Some(LocalAgent {
            name: local,
            agent: Arc::new(InProcessAgent::new(
                NodeOps::new(deployer, manager).with_backups(backups),
            )),
        }))
        .await
        .unwrap();
        let (_, token) = app.create_token(NewToken::admin("e2e")).await.unwrap();
        Self {
            routes: router(app.clone()),
            app,
            token: token.to_string(),
            stop,
            _caddy: caddy,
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

    /// Polls `uri` until `done` accepts the answer.
    async fn wait(&self, uri: &str, done: impl Fn(&Value) -> bool) -> Value {
        let started = Instant::now();
        loop {
            let (_, body) = self.api("GET", uri, None).await;
            if done(&body) {
                return body;
            }
            assert!(started.elapsed() < TIMEOUT, "{uri}: {body}");
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
    }

    /// Waits for a backup or restore to end.
    async fn finished(&self, job: &Value) -> Value {
        let id = job["id"].as_str().unwrap();
        self.wait(&format!("/backups/{id}"), |b| {
            b["status"] == "succeeded" || b["status"] == "failed"
        })
        .await
    }

    async fn restore(&self, id: &Value, target: &str) -> Value {
        let body = json!({ "target": target, "confirm": target });
        let uri = format!("/backups/{}/restore", id.as_str().unwrap());
        let (status, job) = self.api("POST", &uri, Some(body)).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{job}");
        self.finished(&job).await
    }
}

/// Runs SQL in the database container and returns what it prints.
async fn sql(scope: &TestScope, container: &str, query: &str) -> String {
    let command = ["psql", "-U", "app", "-d", "app", "-X", "-qAt", "-c", query];
    let out = DockerHost::new(scope.docker.clone())
        .exec(container, &command, None)
        .await
        .unwrap();
    let error = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.code, 0, "{query}: {error}");
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

#[tokio::test]
#[ignore = "requires Docker and pulls postgres"]
async fn a_database_is_backed_up_and_restored_through_the_api() {
    TestScope::new()
        .run(async |scope| {
            let dir = tempfile::tempdir().unwrap();
            let stack = Stack::start(scope, dir.path()).await;
            let project = scope.prefix.as_str();
            let service = format!("/projects/{project}/services/db");
            let target = format!("{project}/db");
            let (status, created) = stack
                .api(
                    "POST",
                    "/templates/postgresql/instantiate",
                    Some(json!({ "project": project })),
                )
                .await;
            assert_eq!(status, StatusCode::CREATED, "{created}");
            let deployed = stack
                .wait(&format!("{service}/deployments?limit=1"), |list| {
                    let status = &list[0]["status"];
                    status == "succeeded" || status == "failed"
                })
                .await;
            assert_eq!(deployed[0]["status"], "succeeded", "{deployed}");
            let containers = scope.runtime.list_containers(&Labels::new()).await.unwrap();
            let db = containers
                .into_iter()
                .find(|c| c.name.contains(&format!("{project}--db-")))
                .unwrap()
                .name;
            let show = "SELECT string_agg(body, ',' ORDER BY id) FROM notes";
            sql(scope, &db, "CREATE TABLE notes (id serial, body text)").await;
            sql(
                scope,
                &db,
                "INSERT INTO notes (body) VALUES ('one'), ('two')",
            )
            .await;

            // The suggestion is a working policy.
            let (_, mut policy) = stack
                .api("GET", &format!("{service}/backup-suggestion"), None)
                .await;
            assert_eq!(policy["engine"], "postgres", "{policy}");
            policy["schedule"] = json!("daily 03:00");
            let (status, policy) = stack
                .api("POST", &format!("{service}/backup-policies"), Some(policy))
                .await;
            assert_eq!(status, StatusCode::CREATED, "{policy}");
            let run = format!("/backup-policies/{}/run", policy["id"].as_str().unwrap());
            let (status, started) = stack.api("POST", &run, None).await;
            assert_eq!(status, StatusCode::ACCEPTED, "{started}");
            let backup = stack.finished(&started[0]).await;
            assert_eq!(backup["status"], "succeeded", "{backup}");
            assert_eq!(backup["restorable"], true);
            let file = dir
                .path()
                .join("backups")
                .join(backup["key"].as_str().unwrap());
            assert_eq!(
                backup["size"].as_u64(),
                Some(file.metadata().unwrap().len())
            );

            // Restored: the change is gone, and its own backup brings it back.
            sql(scope, &db, "UPDATE notes SET body = 'changed'").await;
            let wrong = json!({ "target": target, "confirm": "db" });
            let uri = format!("/backups/{}/restore", backup["id"].as_str().unwrap());
            let (status, _) = stack.api("POST", &uri, Some(wrong)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            let restored = stack.restore(&backup["id"], &target).await;
            assert_eq!(restored["status"], "succeeded", "{restored}");
            assert_eq!(sql(scope, &db, show).await, "one,two");
            let (_, history) = stack
                .api(
                    "GET",
                    &format!("/backups?project={project}&service=db"),
                    None,
                )
                .await;
            let safety = history
                .as_array()
                .unwrap()
                .iter()
                .find(|b| b["kind"] == "pre_restore")
                .unwrap();
            assert_eq!(safety["status"], "succeeded", "{safety}");
            let undone = stack.restore(&safety["id"], &target).await;
            assert_eq!(undone["status"], "succeeded", "{undone}");
            assert_eq!(sql(scope, &db, show).await, "changed,changed");

            // A damaged file is refused before the database is touched.
            let bytes = std::fs::read(&file).unwrap();
            std::fs::write(&file, &bytes[..bytes.len() / 2]).unwrap();
            let failed = stack.restore(&backup["id"], &target).await;
            assert_eq!(failed["status"], "failed", "{failed}");
            assert_eq!(sql(scope, &db, show).await, "changed,changed");

            // Deleting removes the file; the history outlives the project.
            let uri = format!("/backups/{}", backup["id"].as_str().unwrap());
            let (status, body) = stack.api("DELETE", &uri, None).await;
            assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
            assert!(!file.exists());
            let (status, _) = stack
                .api("DELETE", &format!("/projects/{project}"), None)
                .await;
            assert_eq!(status, StatusCode::NO_CONTENT);
            let (_, history) = stack
                .api("GET", &format!("/backups?project={project}"), None)
                .await;
            assert!(history[0]["id"].is_string(), "{history}");
            stack.stop.cancel();
            stack.app.shutdown().await;
        })
        .await;
}
