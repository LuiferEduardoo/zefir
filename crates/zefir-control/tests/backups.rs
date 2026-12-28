//! Database backups through the HTTP API and the schedule, with fake agents
//! that record the commands they get and a clock the test moves: credentials,
//! policies, the schedule and offline nodes, retention, restores, deletion and
//! alerts.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod support;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt as _;
use zefir_adapters::crypto::Argon2idHasher;
use zefir_adapters::sqlite::{
    SqliteAlertChannelRepository, SqliteAlertRepository, SqliteApiTokenRepository,
    SqliteAuditRepository, SqliteDomainRepository, SqliteProjectRepository,
    SqliteRegistryCredentialRepository, SqliteSecretRepository, SqliteServiceRepository,
    SqliteSessionRepository, SqliteUserRepository, SqliteWebhookRepository,
};
use zefir_agent::{AgentError, DeployRequest, ServiceDefinition};
use zefir_control::agent::NodeAgent;
use zefir_control::app::{ControlOptions, ControlPlane, NewToken, Repositories};
use zefir_control::backups::BackupSink;
use zefir_control::fleet::DirectoryEntry;
use zefir_control::http::router;
use zefir_control::monitoring::{HubOptions, HubPorts, LiveEvent, MonitoringHub};
use zefir_domain::backup::{
    BackupJob, DeleteBackup, JobKind, JobPhase, RestoreBackup, RunBackup, SafetyBackup,
    StorageTarget, StoredObject,
};
use zefir_domain::ports::{Clock as _, ManualClock};
use zefir_domain::{BackupId, Deployment, Node, ServiceId, Timestamp};

use support::{CpDb, NullNotifier, backup_ports};

/// Monday 2026-12-28 00:00 UTC.
const MONDAY: i64 = 1_798_416_000_000;
const S3_SECRET: &str = "s3-canary-secret";
const DB: &str = "/projects/shop/services/db";

#[derive(Debug, Clone, PartialEq)]
enum Sent {
    Run(RunBackup),
    Restore(RestoreBackup),
    Delete(DeleteBackup),
}

/// A node that records its backup commands and answers as told.
struct FakeAgent {
    connected: AtomicBool,
    supported: AtomicBool,
    sent: Mutex<Vec<Sent>>,
    /// The answer to the next commands; `None` accepts them.
    refuse: Mutex<Option<fn() -> AgentError>>,
}

impl Default for FakeAgent {
    fn default() -> Self {
        Self {
            connected: AtomicBool::new(true),
            supported: AtomicBool::new(true),
            sent: Mutex::default(),
            refuse: Mutex::default(),
        }
    }
}

impl FakeAgent {
    fn receive(&self, command: Sent) -> Result<(), AgentError> {
        let refusal = *self.refuse.lock().unwrap();
        self.sent.lock().unwrap().push(command);
        refusal.map_or(Ok(()), |refuse| Err(refuse()))
    }

    fn refuse(&self, with: Option<fn() -> AgentError>) {
        *self.refuse.lock().unwrap() = with;
    }

    fn take(&self) -> Vec<Sent> {
        std::mem::take(&mut *self.sent.lock().unwrap())
    }

    fn take_run(&self) -> RunBackup {
        match self.take().as_slice() {
            [Sent::Run(run)] => run.clone(),
            other => panic!("one backup was expected: {other:?}"),
        }
    }

    fn take_restore(&self) -> RestoreBackup {
        match self.take().as_slice() {
            [Sent::Restore(restore)] => restore.clone(),
            other => panic!("one restore was expected: {other:?}"),
        }
    }
}

#[async_trait]
impl NodeAgent for FakeAgent {
    fn is_connected(&self) -> bool {
        self.connected.load(Ordering::SeqCst)
    }
    fn supports_backups(&self) -> bool {
        self.is_connected() && self.supported.load(Ordering::SeqCst)
    }
    async fn run_backup(&self, d: ServiceDefinition, run: RunBackup) -> Result<(), AgentError> {
        assert!(d.secrets.contains_key(&run.access.password_key));
        self.receive(Sent::Run(run))
    }
    async fn restore_backup(
        &self,
        _d: ServiceDefinition,
        restore: RestoreBackup,
    ) -> Result<(), AgentError> {
        self.receive(Sent::Restore(restore))
    }
    async fn delete_backup(&self, delete: DeleteBackup) -> Result<(), AgentError> {
        self.receive(Sent::Delete(delete))
    }
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        Ok(request.deployment)
    }
    async fn recover(
        &self,
        deployment: Deployment,
        _d: ServiceDefinition,
    ) -> Result<Deployment, AgentError> {
        Ok(deployment)
    }
    async fn start(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
    async fn stop(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
    async fn restart(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
    async fn remove(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
    async fn sync_route(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
}

/// A Control Plane with two nodes and the `PostgreSQL` service `shop/db` on
/// `edge-1`.
struct Harness {
    app: Arc<ControlPlane>,
    router: Router,
    token: String,
    db: CpDb,
    clock: Arc<ManualClock>,
    sink: BackupSink,
    hub: Arc<MonitoringHub>,
    nodes: [Node; 2],
    agents: [Arc<FakeAgent>; 2],
    _dir: TempDir,
}

async fn harness() -> Harness {
    let dir = TempDir::new().unwrap();
    let db = CpDb::open(&dir).await;
    let pool = db.pool.clone();
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(MONDAY)));
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        registries: Arc::new(SqliteRegistryCredentialRepository::new(pool.clone())),
        releases: db.releases.clone(),
        deployments: db.deployments.clone(),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
        nodes: db.nodes.clone(),
    };
    let hub = Arc::new(MonitoringHub::new(
        HubPorts {
            alerts: Arc::new(SqliteAlertRepository::new(pool.clone())),
            channels: Arc::new(SqliteAlertChannelRepository::new(pool.clone())),
            cipher: db.cipher.clone(),
            notifier: Arc::new(NullNotifier),
            clock: clock.clone(),
        },
        HubOptions::default(),
        CancellationToken::new(),
    ));
    let sink = BackupSink::new(backup_ports(&pool), Some(hub.clone()), clock.clone());
    let app = Arc::new(
        ControlPlane::new(
            repos,
            db.cipher.clone(),
            Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
            clock.clone(),
            ControlOptions::default(),
        )
        .with_backups(backup_ports(&pool), sink.clone())
        .with_monitoring(hub.clone()),
    );
    let nodes = [db.node("edge-1").await, db.node("edge-2").await];
    let agents = [Arc::new(FakeAgent::default()), Arc::default()];
    for (node, agent) in nodes.iter().zip(&agents) {
        app.fleet().insert(DirectoryEntry {
            id: node.id,
            name: node.name.clone(),
            local: false,
            agent: agent.clone(),
        });
    }
    let (_, token) = app.create_token(NewToken::admin("root")).await.unwrap();
    let h = Harness {
        router: router(app.clone()),
        app,
        token: token.to_string(),
        db,
        clock,
        sink,
        hub,
        nodes,
        agents,
        _dir: dir,
    };
    h.ok("POST", "/projects", json!({ "name": "shop" })).await;
    h.postgres("db", "node:edge-1").await;
    h
}

impl Harness {
    async fn call(&self, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{uri}"))
            .header(header::AUTHORIZATION, format!("Bearer {}", self.token))
            .header(header::CONTENT_TYPE, "application/json")
            .body(if body.is_null() {
                Body::empty()
            } else {
                Body::from(body.to_string())
            })
            .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        assert!(!body.to_string().contains(S3_SECRET), "{method} {uri}");
        (status, body)
    }

    async fn ok(&self, method: &str, uri: &str, body: Value) -> Value {
        let (status, body) = self.call(method, uri, body).await;
        assert!(status.is_success(), "{method} {uri}: {status} {body}");
        body
    }

    /// The error of a refused request.
    async fn refused(&self, method: &str, uri: &str, body: Value, expected: StatusCode) -> String {
        let (status, body) = self.call(method, uri, body).await;
        assert_eq!(status, expected, "{method} {uri}: {body}");
        body["error"].as_str().unwrap().to_owned()
    }

    async fn postgres(&self, name: &str, placement: &str) -> ServiceId {
        let service = self
            .ok(
                "POST",
                "/projects/shop/services",
                json!({
                    "name": name,
                    "image": "postgres:18",
                    "placement": placement,
                    "env": { "POSTGRES_USER": "app", "PLAIN_PASSWORD": "x" },
                    "secrets": ["POSTGRES_PASSWORD"],
                }),
            )
            .await;
        self.ok(
            "PUT",
            &format!("/projects/shop/services/{name}/secrets/POSTGRES_PASSWORD"),
            json!({ "value": "db-canary" }),
        )
        .await;
        service["id"].as_str().unwrap().parse().unwrap()
    }

    async fn destination(&self) -> String {
        let destination = self.ok("POST", "/backup-destinations", s3("offsite")).await;
        destination["id"].as_str().unwrap().to_owned()
    }

    async fn policy(&self, overrides: Value) -> String {
        let body = merged(policy(), overrides);
        let created = self
            .ok("POST", &format!("{DB}/backup-policies"), body)
            .await;
        created["id"].as_str().unwrap().to_owned()
    }

    async fn run(&self, policy: &str) -> Value {
        let started = self
            .ok(
                "POST",
                &format!("/backup-policies/{policy}/run"),
                Value::Null,
            )
            .await;
        started[0].clone()
    }

    async fn backups(&self) -> Vec<Value> {
        let list = self.ok("GET", "/backups", Value::Null).await;
        list.as_array().unwrap().clone()
    }

    async fn backup(&self, id: &str) -> Value {
        self.ok("GET", &format!("/backups/{id}"), Value::Null).await
    }

    async fn service_id(&self, id: BackupId) -> ServiceId {
        let view = self.app.backup(id).await.unwrap();
        view.record.service_id
    }

    /// Reports a job from `edge-1`.
    async fn report(&self, job: &BackupJob) {
        self.sink
            .apply(Some(self.nodes[0].id), &self.nodes[0].name, job)
            .await
            .unwrap();
    }

    async fn job(&self, id: BackupId, kind: JobKind) -> BackupJob {
        BackupJob::queued(id, self.service_id(id).await, kind, self.clock.now())
    }

    async fn succeed(&self, run: &RunBackup) {
        let mut job = self.job(run.id, JobKind::Backup).await;
        job.enter(JobPhase::Dumping, self.clock.now());
        self.report(&job).await;
        job.object = Some(object(run.key.clone()));
        job.succeed(self.clock.now());
        self.report(&job).await;
    }

    async fn fail(&self, id: BackupId, kind: JobKind) {
        let mut job = self.job(id, kind).await;
        job.enter(JobPhase::Verifying, self.clock.now());
        job.fail("no space left", self.clock.now());
        self.report(&job).await;
    }

    async fn tick(&self) {
        self.app.backup_tick().await;
    }

    /// `(title, severity)` of every alert, newest first.
    async fn alerts(&self) -> Vec<(String, String)> {
        let list = self.ok("GET", "/alerts", Value::Null).await;
        list.as_array()
            .unwrap()
            .iter()
            .map(|a| {
                assert_eq!(a["kind"], "backup_failed");
                (
                    a["title"].as_str().unwrap().to_owned(),
                    a["severity"].as_str().unwrap().to_owned(),
                )
            })
            .collect()
    }

    /// A finished manual backup of `shop/db`, on `destination`.
    async fn finished(&self, destination: &str) -> RunBackup {
        let policy = self.policy(json!({ "destination": destination })).await;
        self.run(&policy).await;
        let run = self.agents[0].take_run();
        self.succeed(&run).await;
        run
    }
}

fn object(key: zefir_domain::backup::BackupKey) -> StoredObject {
    StoredObject {
        key,
        size: 1234,
        sha256: "ab".repeat(32),
    }
}

fn merged(mut base: Value, overrides: Value) -> Value {
    let Value::Object(overrides) = overrides else {
        panic!("an object: {overrides}");
    };
    base.as_object_mut().unwrap().extend(overrides);
    base
}

fn s3(name: &str) -> Value {
    json!({
        "name": name,
        "endpoint": "https://s3.example.com",
        "region": "auto",
        "bucket": "backups",
        "prefix": "zefir",
        "access_key_id": "AKID",
        "secret_access_key": S3_SECRET,
    })
}

fn policy() -> Value {
    json!({
        "engine": "postgres",
        "database": "app",
        "username": "app",
        "password_key": "POSTGRES_PASSWORD",
        "schedule": "manual",
    })
}

fn restore_into(target: &str) -> Value {
    json!({ "target": target, "confirm": target })
}

// --- Destinations ----------------------------------------------------------------

#[tokio::test]
async fn the_secret_of_a_destination_is_sealed_and_bound_to_its_server() {
    let h = harness().await;
    let mut body = s3("offsite");
    body.as_object_mut().unwrap().remove("secret_access_key");
    h.refused(
        "POST",
        "/backup-destinations",
        body.clone(),
        StatusCode::BAD_REQUEST,
    )
    .await;
    let id = h.destination().await;
    let sealed: Vec<u8> = sqlx::query_scalar("SELECT ciphertext FROM backup_destinations")
        .fetch_one(&h.db.pool)
        .await
        .unwrap();
    assert!(
        !sealed
            .windows(S3_SECRET.len())
            .any(|w| w == S3_SECRET.as_bytes())
    );
    let list = h.ok("GET", "/backup-destinations", Value::Null).await;
    assert_eq!(list[0]["access_key_id"], "AKID");
    assert_eq!(list[0]["addressing"], "path");
    let clash = h
        .refused(
            "POST",
            "/backup-destinations",
            s3("offsite"),
            StatusCode::CONFLICT,
        )
        .await;
    assert!(clash.contains("already exists"), "{clash}");

    // A new name or region keeps the secret; another server needs it again.
    let uri = format!("/backup-destinations/{id}");
    let renamed = merged(body.clone(), json!({ "name": "cloud", "region": "eu" }));
    assert_eq!(h.ok("PUT", &uri, renamed).await["name"], "cloud");
    for change in [
        json!({ "endpoint": "https://evil.example.com" }),
        json!({ "bucket": "other" }),
        json!({ "access_key_id": "OTHER" }),
    ] {
        let error = h
            .refused(
                "PUT",
                &uri,
                merged(body.clone(), change),
                StatusCode::BAD_REQUEST,
            )
            .await;
        assert!(error.contains("enter the secret"), "{error}");
    }
    h.ok(
        "PUT",
        &uri,
        merged(
            body,
            json!({ "bucket": "other", "secret_access_key": S3_SECRET }),
        ),
    )
    .await;
    // The re-sealed secret still opens: it reaches the node with the command.
    let policy = h.policy(json!({ "destination": id })).await;
    h.run(&policy).await;
    let run = h.agents[0].take_run();
    let StorageTarget::S3(access) = &run.target else {
        panic!("an S3 target");
    };
    assert_eq!(access.secret_key.expose(), S3_SECRET.as_bytes());
    assert_eq!(access.location.bucket, "other");
    assert!(
        run.key.as_str().starts_with("zefir/shop/db/app/"),
        "{}",
        run.key
    );

    let error = h
        .refused(
            "POST",
            "/backup-destinations",
            merged(
                s3("bad"),
                json!({ "endpoint": "https://user:hunter2@s3.example.com" }),
            ),
            StatusCode::BAD_REQUEST,
        )
        .await;
    assert!(!error.contains("hunter2"), "{error}");
}

#[tokio::test]
async fn a_destination_in_use_is_neither_deleted_nor_moved() {
    let h = harness().await;
    let id = h.destination().await;
    let uri = format!("/backup-destinations/{id}");
    let run = h.finished(&id).await;
    let policy = h
        .ok("GET", &format!("{DB}/backup-policies"), Value::Null)
        .await[0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    h.refused("DELETE", &uri, Value::Null, StatusCode::CONFLICT)
        .await;
    let error = h
        .refused(
            "PUT",
            &uri,
            merged(s3("offsite"), json!({ "bucket": "elsewhere" })),
            StatusCode::CONFLICT,
        )
        .await;
    assert!(error.contains("add another destination"), "{error}");

    // Without the policy its backup still holds the destination.
    h.ok("DELETE", &format!("/backup-policies/{policy}"), Value::Null)
        .await;
    let error = h
        .refused("DELETE", &uri, Value::Null, StatusCode::CONFLICT)
        .await;
    assert!(error.contains("forget"), "{error}");
    h.ok("DELETE", &format!("/backups/{}", run.id), Value::Null)
        .await;
    assert!(matches!(&h.agents[0].take()[..], [Sent::Delete(d)] if d.key == run.key));
    h.ok("DELETE", &uri, Value::Null).await;
    assert_eq!(
        h.ok("GET", "/backup-destinations", Value::Null).await,
        json!([])
    );
}

// --- Policies --------------------------------------------------------------------

#[tokio::test]
async fn policies_are_suggested_and_checked_against_their_service() {
    let h = harness().await;
    let suggestion = h
        .ok("GET", &format!("{DB}/backup-suggestion"), Value::Null)
        .await;
    assert_eq!(
        suggestion,
        json!({
            "engine": "postgres",
            "database": "app",
            "username": "app",
            "password_key": "POSTGRES_PASSWORD",
        })
    );
    for (change, reason) in [
        (json!({ "engine": "mysql" }), "runs PostgreSQL"),
        (json!({ "database": "" }), "is required"),
        (json!({ "database": "--all" }), "database"),
        (
            json!({ "password_key": "PLAIN_PASSWORD" }),
            "make it a secret",
        ),
        (json!({ "password_key": "OTHER" }), "not a secret"),
        (json!({ "schedule": "hourly" }), "schedule"),
        (json!({ "keep": 0 }), "between 1 and 365"),
    ] {
        let error = h
            .refused(
                "POST",
                &format!("{DB}/backup-policies"),
                merged(policy(), change.clone()),
                StatusCode::BAD_REQUEST,
            )
            .await;
        assert!(error.contains(reason), "{change}: {error}");
    }
    h.refused(
        "POST",
        &format!("{DB}/backup-policies"),
        merged(
            policy(),
            json!({ "destination": "00000000-0000-7000-8000-000000000000" }),
        ),
        StatusCode::NOT_FOUND,
    )
    .await;

    let id = h.policy(json!({ "schedule": "daily 03:00" })).await;
    let uri = format!("/backup-policies/{id}");
    let stored = h
        .ok("GET", &format!("{DB}/backup-policies"), Value::Null)
        .await;
    assert_eq!(stored[0]["next_run_at"], MONDAY + 3 * 3_600_000);
    assert_eq!(stored[0]["keep"], 7);
    assert_eq!(stored[0]["destination"], "local");
    let updated = h
        .ok(
            "PUT",
            &uri,
            merged(policy(), json!({ "schedule": "manual", "keep": 3 })),
        )
        .await;
    assert_eq!(updated["next_run_at"], Value::Null);
    assert_eq!(updated["keep"], 3);
    h.ok("DELETE", &uri, Value::Null).await;
    h.refused("DELETE", &uri, Value::Null, StatusCode::NOT_FOUND)
        .await;
}

// --- Running ---------------------------------------------------------------------

#[tokio::test]
async fn backing_up_now_records_progress_and_runs_one_job_at_a_time() {
    let h = harness().await;
    let mut events = h.hub.subscribe();
    let policy = h.policy(json!({})).await;
    let started = h.run(&policy).await;
    assert_eq!(started["status"], "queued");
    assert_eq!(started["kind"], "manual");
    assert_eq!(started["node"], "edge-1");
    assert_eq!(started["requested_by"], "root");
    let run = h.agents[0].take_run();
    assert_eq!(run.id.to_string(), started["id"]);
    assert_eq!(run.previous_size, None);

    let error = h
        .refused(
            "POST",
            &format!("/backup-policies/{policy}/run"),
            Value::Null,
            StatusCode::CONFLICT,
        )
        .await;
    assert!(error.contains("already running"), "{error}");
    h.refused(
        "DELETE",
        &format!("/backups/{}", run.id),
        Value::Null,
        StatusCode::CONFLICT,
    )
    .await;

    h.succeed(&run).await;
    let id = run.id.to_string();
    let done = h.backup(&id).await;
    assert_eq!(
        (&done["status"], &done["size"]),
        (&json!("succeeded"), &json!(1234))
    );
    assert_eq!(done["restorable"], true);
    // An old report changes nothing.
    h.report(&h.job(run.id, JobKind::Backup).await).await;
    assert_eq!(h.backup(&id).await, done);
    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let LiveEvent::Backup { record, .. } = event {
            seen.push(record.status.to_string());
        }
    }
    assert_eq!(seen, ["queued", "running", "succeeded"]);

    // The next one knows the size of the last.
    h.run(&policy).await;
    assert_eq!(h.agents[0].take_run().previous_size, Some(1234));
    assert_eq!(h.alerts().await, [] as [(String, String); 0]);
    let audit = h.ok("GET", "/audit?limit=1", Value::Null).await;
    assert_eq!(audit[0]["action"], "backup.run");
}

#[tokio::test]
async fn a_node_that_cannot_back_up_is_refused() {
    let h = harness().await;
    let policy = h.policy(json!({})).await;
    let run = format!("/backup-policies/{policy}/run");
    h.agents[0].supported.store(false, Ordering::SeqCst);
    let error = h
        .refused("POST", &run, Value::Null, StatusCode::CONFLICT)
        .await;
    assert!(error.contains("update it"), "{error}");
    h.agents[0].connected.store(false, Ordering::SeqCst);
    let error = h
        .refused("POST", &run, Value::Null, StatusCode::SERVICE_UNAVAILABLE)
        .await;
    assert!(error.contains("offline"), "{error}");
    assert_eq!(h.backups().await, [] as [Value; 0]);
}

#[tokio::test]
async fn reports_of_another_node_or_job_are_dropped() {
    let h = harness().await;
    let policy = h.policy(json!({})).await;
    h.run(&policy).await;
    let run = h.agents[0].take_run();
    let mut job = h.job(run.id, JobKind::Backup).await;
    job.object = Some(object(run.key.clone()));
    job.succeed(h.clock.now());
    h.sink
        .apply(Some(h.nodes[1].id), &h.nodes[1].name, &job)
        .await
        .unwrap();
    assert_eq!(h.backup(&run.id.to_string()).await["status"], "queued");
    job.id = BackupId::generate();
    h.report(&job).await;
    assert_eq!(h.backups().await.len(), 1);
}

// --- Schedule --------------------------------------------------------------------

#[tokio::test]
async fn a_missed_run_happens_once() {
    let h = harness().await;
    h.policy(json!({ "schedule": "daily 03:00" })).await;
    h.tick().await;
    assert_eq!(h.backups().await, [] as [Value; 0], "not due yet");
    // Three days of downtime.
    h.clock.advance(Duration::from_hours(3 * 24 + 4));
    h.tick().await;
    let run = h.agents[0].take_run();
    h.succeed(&run).await;
    h.tick().await;
    assert_eq!(h.agents[0].take(), [] as [Sent; 0]);
    let policies = h
        .ok("GET", &format!("{DB}/backup-policies"), Value::Null)
        .await;
    assert_eq!(
        policies[0]["next_run_at"],
        MONDAY + (4 * 24 + 3) * 3_600_000
    );
    assert_eq!(h.backups().await[0]["kind"], "scheduled");
}

#[tokio::test]
async fn a_scheduled_backup_waits_an_hour_for_its_node() {
    let h = harness().await;
    h.policy(json!({ "schedule": "daily 03:00" })).await;
    h.agents[0].connected.store(false, Ordering::SeqCst);
    h.clock.advance(Duration::from_hours(3));
    h.tick().await;
    h.clock.advance(Duration::from_mins(30));
    h.tick().await;
    assert_eq!(h.backups().await[0]["status"], "queued");
    h.agents[0].connected.store(true, Ordering::SeqCst);
    // An answer that got lost: the same job is sent again.
    h.agents[0].refuse(Some(|| AgentError::Unavailable("no answer".into())));
    h.tick().await;
    let first = h.agents[0].take_run();
    h.agents[0].refuse(None);
    h.tick().await;
    assert_eq!(h.agents[0].take_run().id, first.id);
    h.tick().await;
    assert_eq!(h.agents[0].take(), [] as [Sent; 0], "sent and accepted");
    h.succeed(&first).await;
    assert_eq!(h.alerts().await, [] as [(String, String); 0]);

    h.agents[0].connected.store(false, Ordering::SeqCst);
    h.clock.advance(Duration::from_hours(24));
    h.tick().await;
    h.clock.advance(Duration::from_hours(1));
    h.tick().await;
    let skipped = &h.backups().await[0];
    assert_eq!(skipped["status"], "failed");
    assert!(skipped["error"].as_str().unwrap().contains("offline"));
    assert_eq!(
        h.alerts().await,
        [(
            "Backup of shop/db (app) on edge-1 failed".to_owned(),
            "warning".to_owned()
        )]
    );
}

#[tokio::test]
async fn overlapping_policies_take_turns_and_a_slow_one_skips_a_run() {
    let h = harness().await;
    h.policy(json!({ "schedule": "daily 03:00" })).await;
    h.policy(json!({ "schedule": "daily 03:00", "database": "billing" }))
        .await;
    h.clock.advance(Duration::from_hours(3));
    h.tick().await;
    let first = h.agents[0].take_run();
    h.tick().await;
    assert_eq!(h.agents[0].take(), [] as [Sent; 0], "the second waits");
    h.succeed(&first).await;
    h.tick().await;
    let second = h.agents[0].take_run();
    assert_ne!(first.access.database, second.access.database);
    assert_eq!(h.alerts().await, [] as [(String, String); 0]);

    // The second runs for a whole day (its node keeps reporting).
    let mut job = h.job(second.id, JobKind::Backup).await;
    for _ in 0..4 {
        h.clock.advance(Duration::from_hours(6));
        job.enter(JobPhase::Dumping, h.clock.now());
        h.report(&job).await;
    }
    h.tick().await;
    let list = h.backups().await;
    let skipped: Vec<_> = list.iter().filter(|b| b["status"] == "failed").collect();
    assert_eq!(skipped.len(), 1);
    assert_eq!(skipped[0]["database"], "billing");
    assert!(skipped[0]["error"].as_str().unwrap().contains("skipped"));
    assert_eq!(h.alerts().await.len(), 1);
}

#[tokio::test]
async fn a_silent_job_is_given_up_and_its_late_result_still_counts() {
    let h = harness().await;
    let policy = h.policy(json!({})).await;
    h.run(&policy).await;
    let run = h.agents[0].take_run();
    let mut job = h.job(run.id, JobKind::Backup).await;
    job.enter(JobPhase::Dumping, h.clock.now());
    h.clock.advance(Duration::from_hours(6));
    h.report(&job).await;
    h.clock.advance(Duration::from_hours(6));
    h.tick().await;
    let id = run.id.to_string();
    assert_eq!(h.backup(&id).await["status"], "running", "7 h of silence");
    h.clock.advance(Duration::from_hours(1));
    h.tick().await;
    h.tick().await;
    assert_eq!(h.backup(&id).await["status"], "failed");
    assert_eq!(h.alerts().await.len(), 1);
    h.succeed(&run).await;
    let late = h.backup(&id).await;
    assert_eq!(
        (&late["status"], &late["error"]),
        (&json!("succeeded"), &Value::Null)
    );
}

// --- Retention -------------------------------------------------------------------

#[tokio::test]
async fn retention_deletes_only_after_a_new_success_and_never_the_last_good_one() {
    let h = harness().await;
    let policy = h
        .policy(json!({ "schedule": "daily 03:00", "keep": 2 }))
        .await;
    let manual = {
        h.run(&policy).await;
        let run = h.agents[0].take_run();
        h.succeed(&run).await;
        run
    };
    let next = async || {
        h.clock.advance(Duration::from_hours(24));
        h.tick().await;
        h.agents[0].take_run()
    };
    let mut good = Vec::new();
    for _ in 0..2 {
        let run = next().await;
        h.succeed(&run).await;
        good.push(run);
    }
    // Failures count for nothing, however many.
    for _ in 0..4 {
        let run = next().await;
        h.fail(run.id, JobKind::Backup).await;
    }
    h.tick().await;
    assert_eq!(h.agents[0].take(), [] as [Sent; 0]);

    // Neither does a lower `keep`, until the next success.
    h.ok(
        "PUT",
        &format!("/backup-policies/{policy}"),
        merged(policy_body(), json!({ "keep": 1 })),
    )
    .await;
    h.tick().await;
    assert_eq!(h.agents[0].take(), [] as [Sent; 0]);
    let last = next().await;
    h.succeed(&last).await;

    // A deletion that fails is shown and tried again.
    h.agents[0].refuse(Some(|| AgentError::Remote("bucket: access denied".into())));
    h.tick().await;
    let keys = |sent: Vec<Sent>| -> Vec<String> {
        sent.into_iter()
            .map(|command| match command {
                Sent::Delete(delete) => delete.key.to_string(),
                other => panic!("{other:?}"),
            })
            .collect()
    };
    let expired: Vec<String> = good.iter().map(|run| run.key.to_string()).collect();
    assert_eq!(keys(h.agents[0].take()), expired);
    let shown = h.backup(&good[0].id.to_string()).await;
    assert_eq!(shown["deleting"], true);
    assert_eq!(shown["restorable"], false);
    assert_eq!(shown["delete_error"], "bucket: access denied");
    h.agents[0].refuse(None);
    for _ in 0..15 {
        h.tick().await;
    }
    assert_eq!(keys(h.agents[0].take()), expired);

    let left: Vec<String> = h
        .backups()
        .await
        .iter()
        .filter(|b| b["status"] == "succeeded")
        .map(|b| b["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(left, [last.id.to_string(), manual.id.to_string()]);
}

fn policy_body() -> Value {
    merged(policy(), json!({ "schedule": "daily 03:00" }))
}

// --- Restore ---------------------------------------------------------------------

#[tokio::test]
async fn a_restore_needs_the_target_twice_and_records_its_safety_backup() {
    let h = harness().await;
    let backup = h.finished("local").await;
    let uri = format!("/backups/{}/restore", backup.id);
    for body in [
        json!({ "target": "shop/db", "confirm": "shop/DB" }),
        json!({ "target": "db", "confirm": "db" }),
    ] {
        h.refused("POST", &uri, body, StatusCode::BAD_REQUEST).await;
    }
    h.refused(
        "POST",
        &uri,
        restore_into("shop/nope"),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(h.agents[0].take(), [] as [Sent; 0]);

    let restore = h.ok("POST", &uri, restore_into("shop/db")).await;
    assert_eq!(restore["kind"], "restore");
    assert_eq!(restore["source_id"], backup.id.to_string());
    let sent = h.agents[0].take_restore();
    assert_eq!(sent.object, object(backup.key.clone()));
    assert_eq!(sent.access, backup.access);
    let safety = sent.safety.clone().expect("a safety backup by default");
    assert_ne!(safety.key, backup.key);

    // Its source cannot disappear meanwhile, nor another job start.
    h.refused(
        "DELETE",
        &format!("/backups/{}", backup.id),
        Value::Null,
        StatusCode::CONFLICT,
    )
    .await;
    h.refused("POST", &uri, restore_into("shop/db"), StatusCode::CONFLICT)
        .await;
    h.tick().await;
    assert_eq!(h.agents[0].take(), [] as [Sent; 0], "never sent twice");

    let mut job = h.job(sent.id, JobKind::Restore).await;
    job.enter(JobPhase::Restoring, h.clock.now());
    job.safety = Some(SafetyBackup {
        id: safety.id,
        object: object(safety.key.clone()),
    });
    h.report(&job).await;
    h.report(&job).await;
    let recorded = h.backup(&safety.id.to_string()).await;
    assert_eq!(recorded["kind"], "pre_restore");
    assert_eq!(recorded["restorable"], true);
    job.fail("the database is incomplete", h.clock.now());
    h.report(&job).await;
    let failed = h.backup(&sent.id.to_string()).await;
    assert_eq!(failed["error"], "the database is incomplete");
    assert_eq!(failed["restorable"], false);
    assert_eq!(
        h.alerts().await,
        [(
            "Restore of shop/db (app) on edge-1 failed".to_owned(),
            "critical".to_owned()
        )]
    );
    assert_eq!(h.backups().await.len(), 3);

    // The safety backup can be declined, and is itself restorable.
    let body = merged(restore_into("shop/db"), json!({ "safety_backup": false }));
    h.ok("POST", &format!("/backups/{}/restore", safety.id), body)
        .await;
    assert_eq!(h.agents[0].take_restore().safety, None);
}

#[tokio::test]
async fn a_restore_that_never_left_is_not_recorded() {
    let h = harness().await;
    let backup = h.finished("local").await;
    let uri = format!("/backups/{}/restore", backup.id);
    h.agents[0].refuse(Some(|| AgentError::Offline("node offline".into())));
    h.refused(
        "POST",
        &uri,
        restore_into("shop/db"),
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    assert_eq!(h.backups().await.len(), 1);
    h.agents[0].take();
    // An answer that got lost: it may be running, so it is kept but not
    // sent again.
    h.agents[0].refuse(Some(|| AgentError::Unavailable("no answer".into())));
    let restore = h.ok("POST", &uri, restore_into("shop/db")).await;
    assert_eq!(restore["status"], "queued");
    h.agents[0].take();
    h.tick().await;
    assert_eq!(h.agents[0].take(), [] as [Sent; 0]);
}

#[tokio::test]
async fn backups_outlive_their_service_and_restore_into_another() {
    let h = harness().await;
    let destination = h.destination().await;
    let offsite = h.finished(&destination).await;
    let local = h.finished("local").await;
    h.ok("DELETE", DB, Value::Null).await;
    let kept = h
        .ok("GET", "/backups?project=shop&service=db", Value::Null)
        .await;
    assert_eq!(kept.as_array().unwrap().len(), 2);
    assert_eq!(kept[1]["destination_name"], "offsite");

    // `db2` runs on the other node, with another user.
    h.postgres("db2", "node:edge-2").await;
    let error = h
        .refused(
            "POST",
            &format!("/backups/{}/restore", local.id),
            restore_into("shop/db2"),
            StatusCode::CONFLICT,
        )
        .await;
    assert!(error.contains("disk of a node"), "{error}");
    h.ok(
        "POST",
        &format!("/backups/{}/restore", offsite.id),
        restore_into("shop/db2"),
    )
    .await;
    let restore = h.agents[1].take_restore();
    assert_eq!(restore.object.key, offsite.key);
    assert!(
        restore
            .safety
            .unwrap()
            .key
            .as_str()
            .starts_with("zefir/shop/db2/app/")
    );

    h.ok(
        "POST",
        "/projects/shop/services",
        json!({ "name": "other", "image": "mysql:9", "placement": "node:edge-1" }),
    )
    .await;
    let error = h
        .refused(
            "POST",
            &format!("/backups/{}/restore", local.id),
            restore_into("shop/other"),
            StatusCode::CONFLICT,
        )
        .await;
    assert!(error.contains("runs MySQL, not PostgreSQL"), "{error}");
}

#[tokio::test]
async fn a_failed_backup_is_not_restorable_and_a_lost_node_only_forgets() {
    let h = harness().await;
    let policy = h.policy(json!({})).await;
    h.run(&policy).await;
    let failed = h.agents[0].take_run();
    h.fail(failed.id, JobKind::Backup).await;
    let uri = format!("/backups/{}", failed.id);
    h.refused(
        "POST",
        &format!("{uri}/restore"),
        restore_into("shop/db"),
        StatusCode::CONFLICT,
    )
    .await;
    // It has no object: only the record goes.
    h.ok("DELETE", &uri, Value::Null).await;
    assert_eq!(h.agents[0].take(), [] as [Sent; 0]);

    h.run(&policy).await;
    let run = h.agents[0].take_run();
    h.succeed(&run).await;
    h.app.fleet().remove(h.nodes[0].id);
    let uri = format!("/backups/{}", run.id);
    let (status, body) = h.call("DELETE", &uri, Value::Null).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(body["delete_error"].as_str().unwrap().contains("forget"));
    let (status, _) = h
        .call("DELETE", &format!("{uri}?forget=true"), Value::Null)
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(h.backups().await, [] as [Value; 0]);
}
