//! Unit tests of the backup jobs, against a scripted database server and a
//! store in memory.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::MutexGuard;

use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use tokio::sync::Semaphore;
use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_domain::backup::{
    BackupKey, DatabaseEngine, DatabaseIdent, JobStatus, S3Access, S3Addressing, S3Location,
    SafetyTarget, StoredObject,
};
use zefir_domain::naming::ResourceNaming;
use zefir_domain::ports::{
    BackupStore, BackupUpload, ByteStream, ExecEvent, ExecOutput, ExecSpec, InstanceRepository,
    ManualClock, RepositoryError, RuntimeError, StaleUpload, StoreError, VerifiedBackup,
};
use zefir_domain::{
    BackupDestinationId, BackupId, EnvKey, ImageRef, Project, ProjectId, ProjectName, ReleaseId,
    Secret, SecretId, SecretRef, SecretScope, SecretValue, Service, ServiceInstance, ServiceName,
    Timestamp,
};

use super::*;
use crate::testing::{FakeProxy, FakeRuntime, FakeWorkloads, OpLog};

const PASSWORD: &str = "hunter2-secret";

// --- The database server --------------------------------------------------

/// A scripted database server, seen through `docker exec`.
#[derive(Default)]
struct ServerState {
    /// Databases and their contents.
    databases: BTreeMap<String, Vec<u8>>,
    /// Databases that refuse connections.
    closed: BTreeSet<String>,
    /// Every program and SQL text, in order.
    log: Vec<String>,
    /// Programs or SQL texts that fail: what they contain, how many times
    /// more, whether they do their work anyway, and what they say.
    failures: Vec<(&'static str, u32, bool, String)>,
    /// What a dump prints instead of the contents.
    dump: Option<Vec<u8>>,
    /// The output stops without an end.
    cut: bool,
    /// The container is stopped.
    stopped: bool,
}

struct Server {
    state: Mutex<ServerState>,
    /// Programs wait for a permit.
    gate: Semaphore,
}

/// The text between the first pair of `quote`s after `prefix`.
fn quoted<'a>(sql: &'a str, prefix: &str, quote: char) -> &'a str {
    let rest = sql.split_once(prefix).unwrap().1;
    rest.split(quote).nth(1).unwrap()
}

fn option<'a>(argv: &'a [String], name: &str) -> Option<&'a str> {
    argv.iter()
        .find_map(|a| a.strip_prefix(name)?.strip_prefix('='))
}

impl ServerState {
    fn sql(&mut self, sql: &str) -> Result<String, String> {
        for statement in sql.split("; ") {
            if statement.starts_with("SELECT json_build_object") {
                let name = quoted(statement, "datname =", '\'');
                let described = self.databases.contains_key(name).then(|| {
                    serde_json::json!({
                        "owner": "app", "encoding": "UTF8",
                        "row": {"datcollate": "C", "datctype": "C", "datlocprovider": "c"},
                    })
                    .to_string()
                });
                return Ok(described.unwrap_or_default());
            } else if statement.starts_with("SELECT datname") {
                let names: Vec<_> = self
                    .databases
                    .keys()
                    .filter(|name| statement.contains(&format!("'{name}'")))
                    .cloned()
                    .collect();
                return Ok(names.join("\n"));
            } else if statement.starts_with("SELECT SCHEMA_NAME") {
                let name = quoted(statement, "SCHEMA_NAME =", '\'');
                let exists = self.databases.contains_key(name);
                return Ok(if exists {
                    name.to_owned()
                } else {
                    String::new()
                });
            } else if statement.starts_with("CREATE DATABASE") {
                let name = quoted(statement, "CREATE DATABASE", '"').to_owned();
                self.databases.insert(name, vec![]);
            } else if statement.starts_with("DROP DATABASE") {
                let quote = if statement.contains('`') { '`' } else { '"' };
                let name = quoted(statement, "EXISTS", quote);
                self.databases.remove(name);
                self.closed.remove(name);
            } else if statement.contains("RENAME TO") {
                let from = quoted(statement, "ALTER DATABASE", '"');
                let to = quoted(statement, "RENAME TO", '"');
                if self.databases.contains_key(to) {
                    return Err(format!("{to} already exists"));
                }
                let contents = self.databases.remove(from).ok_or("does not exist")?;
                self.databases.insert(to.to_owned(), contents);
                if self.closed.remove(from) {
                    self.closed.insert(to.to_owned());
                }
            } else if statement.contains("ALLOW_CONNECTIONS") {
                let name = quoted(statement, "ALTER DATABASE", '"').to_owned();
                if statement.ends_with("true") {
                    self.closed.remove(&name);
                } else {
                    self.closed.insert(name);
                }
            }
        }
        Ok(String::new())
    }

    fn run(&mut self, argv: &[String], stdin: Option<Vec<u8>>) -> (Vec<u8>, i64, String) {
        let program = if argv[0] == "sh" { &argv[4] } else { &argv[0] }.clone();
        let sql = option(argv, "--command").or_else(|| option(argv, "--execute"));
        let what = sql.map_or(program.clone(), str::to_owned);
        self.log.push(what.clone());
        let mut failure = None;
        if let Some(entry) = self
            .failures
            .iter_mut()
            .find(|(text, left, ..)| *left > 0 && what.contains(text))
        {
            entry.1 -= 1;
            if !entry.2 {
                return (vec![], 1, entry.3.clone());
            }
            failure = Some(entry.3.clone());
        }
        let database = option(argv, "--dbname").or_else(|| option(argv, "--db"));
        let outcome = match (sql, program.as_str()) {
            (Some(sql), _) => self.sql(sql).map(String::into_bytes),
            (None, "pg_dump" | "mysqldump" | "mongodump" | "mariadb-dump") => {
                let name = database.unwrap_or_else(|| argv.last().unwrap());
                let contents = self.databases.get(name).cloned().unwrap_or_default();
                Ok(self.dump.clone().unwrap_or(contents))
            }
            (None, _) => {
                let name = database.unwrap_or("app").to_owned();
                self.databases.insert(name, stdin.unwrap());
                Ok(vec![])
            }
        };
        match (outcome, failure) {
            (Ok(out), None) => (out, 0, "2026 done dumping app.users".to_owned()),
            (_, Some(said)) | (Err(said), None) => (vec![], 1, said),
        }
    }
}

#[async_trait]
impl ContainerExec for Server {
    async fn exec(
        &self,
        container: &str,
        spec: ExecSpec,
        stdin: Option<ByteStream>,
    ) -> Result<ExecOutput, RuntimeError> {
        assert_eq!(container, "live");
        self.gate.acquire().await.unwrap().forget();
        let secret = spec
            .env
            .iter()
            .any(|(_, v)| String::from_utf8_lossy(v.expose()).contains(PASSWORD));
        assert!(secret, "the password goes in the environment");
        assert!(!spec.argv.iter().any(|a| a.contains(PASSWORD)));
        let stdin = match stdin {
            Some(stdin) => Some(
                stdin
                    .try_concat()
                    .await
                    .map_err(|e| RuntimeError::Other(e.to_string()))?,
            ),
            None => None,
        };
        let mut state = self.state.lock().unwrap();
        if state.stopped {
            return Err(RuntimeError::Conflict("not running".into()));
        }
        let (out, code, stderr) = state.run(&spec.argv, stdin);
        let mut events: Vec<_> = out
            .chunks(7)
            .map(|chunk| Ok(ExecEvent::Stdout(chunk.to_vec())))
            .collect();
        if !state.cut {
            events.push(Ok(ExecEvent::Exited { code, stderr }));
        }
        Ok(stream::iter(events).boxed())
    }
}

// --- The store ------------------------------------------------------------

#[derive(Default)]
struct StoreState {
    objects: BTreeMap<String, Vec<u8>>,
    aborted: Vec<String>,
    /// Aborting an upload fails.
    abort_fails: bool,
    begin_error: Option<StoreError>,
    fetch_error: Option<StoreError>,
    cleaned: bool,
}

#[derive(Clone, Default)]
struct Memory(Arc<Mutex<StoreState>>);

impl Memory {
    fn state(&self) -> MutexGuard<'_, StoreState> {
        self.0.lock().unwrap()
    }
}

struct MemoryUpload {
    store: Memory,
    key: BackupKey,
    bytes: Vec<u8>,
}

#[async_trait]
impl BackupUpload for MemoryUpload {
    fn upload_id(&self) -> Option<String> {
        Some(format!("up-{}", self.key))
    }

    async fn write(&mut self, chunk: Vec<u8>) -> Result<(), StoreError> {
        self.bytes.extend(chunk);
        Ok(())
    }

    async fn commit(self: Box<Self>) -> Result<StoredObject, StoreError> {
        let object = object(self.key.as_str(), self.bytes.len());
        let mut state = self.store.state();
        state.objects.insert(self.key.to_string(), self.bytes);
        Ok(object)
    }

    async fn abort(self: Box<Self>) -> Result<(), StoreError> {
        let mut state = self.store.state();
        if state.abort_fails {
            return Err(StoreError::Unavailable("down".into()));
        }
        state.aborted.push(self.key.to_string());
        Ok(())
    }
}

struct MemoryBackup(Vec<u8>);

impl VerifiedBackup for MemoryBackup {
    fn read(&self) -> ByteStream {
        stream::iter([Ok(self.0.clone())]).boxed()
    }
}

#[async_trait]
impl BackupStore for Memory {
    async fn begin(
        &self,
        key: &BackupKey,
        _previous_size: Option<u64>,
    ) -> Result<Box<dyn BackupUpload>, StoreError> {
        if let Some(err) = &self.state().begin_error {
            return Err(err.clone());
        }
        Ok(Box::new(MemoryUpload {
            store: self.clone(),
            key: key.clone(),
            bytes: vec![],
        }))
    }

    async fn fetch(&self, object: &StoredObject) -> Result<Box<dyn VerifiedBackup>, StoreError> {
        let state = self.state();
        if let Some(err) = &state.fetch_error {
            return Err(err.clone());
        }
        match state.objects.get(object.key.as_str()) {
            Some(bytes) => Ok(Box::new(MemoryBackup(bytes.clone()))),
            None => Err(StoreError::NotFound(object.key.clone())),
        }
    }

    async fn delete(&self, key: &BackupKey) -> Result<(), StoreError> {
        self.state().objects.remove(key.as_str());
        Ok(())
    }

    async fn abort_upload(&self, key: &BackupKey, upload_id: &str) -> Result<(), StoreError> {
        assert_eq!(upload_id, format!("up-{key}"));
        self.state().aborted.push(key.to_string());
        Ok(())
    }
}

#[async_trait]
impl BackupStores for Memory {
    fn open(&self, _target: &StorageTarget) -> Result<Arc<dyn BackupStore>, StoreError> {
        Ok(Arc::new(self.clone()))
    }

    async fn clean_partial_files(&self) -> Result<(), StoreError> {
        self.state().cleaned = true;
        Ok(())
    }
}

#[derive(Default)]
struct Reports {
    jobs: Mutex<Vec<BackupJob>>,
    failures: Mutex<u32>,
}

#[async_trait]
impl BackupReporter for Reports {
    async fn report(&self, job: &BackupJob) -> Result<(), AgentError> {
        let mut failures = self.failures.lock().unwrap();
        if *failures > 0 {
            *failures -= 1;
            return Err(step("busy"));
        }
        self.jobs.lock().unwrap().push(job.clone());
        Ok(())
    }
}

/// The jobs of the node. SQLite works on its own thread, which the paused clock
/// of these tests does not wait for; its repository has its own tests.
#[derive(Default)]
struct Jobs(Mutex<Vec<BackupJobRecord>>);

impl Jobs {
    fn select(&self, keep: impl Fn(&BackupJobRecord) -> bool) -> Vec<BackupJobRecord> {
        let jobs = self.0.lock().unwrap();
        jobs.iter().filter(|r| keep(r)).cloned().collect()
    }
}

#[async_trait]
impl BackupJobRepository for Jobs {
    async fn insert(&self, record: &BackupJobRecord) -> Result<bool, RepositoryError> {
        let known = !self.select(|r| r.job.id == record.job.id).is_empty();
        if !known {
            self.0.lock().unwrap().push(record.clone());
        }
        Ok(!known)
    }

    async fn update(&self, record: &BackupJobRecord) -> Result<(), RepositoryError> {
        let mut jobs = self.0.lock().unwrap();
        *jobs.iter_mut().find(|r| r.job.id == record.job.id).unwrap() = record.clone();
        Ok(())
    }

    async fn get(&self, id: BackupId) -> Result<Option<BackupJobRecord>, RepositoryError> {
        Ok(self.select(|r| r.job.id == id).pop())
    }

    async fn unfinished(&self) -> Result<Vec<BackupJobRecord>, RepositoryError> {
        Ok(self.select(|r| !r.job.status.is_terminal()))
    }

    async fn needing_cleanup(&self) -> Result<Vec<BackupJobRecord>, RepositoryError> {
        Ok(self.select(|r| r.needs_cleanup && r.job.status.is_terminal()))
    }

    async fn stale_uploads(
        &self,
        destination: DestinationRef,
    ) -> Result<Vec<StaleUpload>, RepositoryError> {
        let stale = self.select(|r| r.destination == destination && r.job.status.is_terminal());
        Ok(stale
            .into_iter()
            .filter_map(|r| {
                let (key, upload_id) = r.upload?;
                Some(StaleUpload {
                    job: r.job.id,
                    key,
                    upload_id,
                })
            })
            .collect())
    }

    async fn forget_upload(&self, job: BackupId) -> Result<(), RepositoryError> {
        let mut jobs = self.0.lock().unwrap();
        jobs.iter_mut().find(|r| r.job.id == job).unwrap().upload = None;
        Ok(())
    }

    async fn prune(&self, _before: Timestamp) -> Result<u64, RepositoryError> {
        Ok(0)
    }
}

struct Instances(ServiceInstance);

#[async_trait]
impl InstanceRepository for Instances {
    async fn get(&self, service: ServiceId) -> Result<Option<ServiceInstance>, RepositoryError> {
        Ok(Some(self.0.clone()).filter(|i| i.service_id == service))
    }

    async fn put(&self, _instance: &ServiceInstance) -> Result<(), RepositoryError> {
        unreachable!("backups replace no container")
    }

    async fn delete(&self, _service: ServiceId) -> Result<(), RepositoryError> {
        unreachable!("backups remove no container")
    }

    async fn list(&self) -> Result<Vec<ServiceInstance>, RepositoryError> {
        Ok(vec![self.0.clone()])
    }
}

// --- The harness ----------------------------------------------------------

struct Harness {
    server: Arc<Server>,
    store: Memory,
    reports: Arc<Reports>,
    jobs: Arc<Jobs>,
    manager: ServiceManager,
    runner: Arc<BackupRunner>,
    def: ServiceDefinition,
    engine: DatabaseEngine,
    shutdown: CancellationToken,
}

fn definition(cipher: &XChaChaCipher, engine: DatabaseEngine) -> ServiceDefinition {
    let project = Project::new(
        ProjectId::generate(),
        ProjectName::new("shop").unwrap(),
        Timestamp::EPOCH,
    );
    let mut service = Service::new(
        zefir_domain::ServiceId::generate(),
        project.id,
        ServiceName::new("db").unwrap(),
        ImageRef::new(engine.as_str()).unwrap(),
        Timestamp::EPOCH,
    );
    let key = EnvKey::new("DB_PASSWORD").unwrap();
    service.secrets.push(SecretRef { key: key.clone() });
    let scope = SecretScope::Service(service.id);
    let secret = Secret {
        id: SecretId::generate(),
        scope,
        key: key.clone(),
        sealed: cipher
            .seal(&SecretValue::new(PASSWORD), &scope.associated_data(&key))
            .unwrap(),
        created_at: Timestamp::EPOCH,
        updated_at: Timestamp::EPOCH,
    };
    ServiceDefinition::new(project, service).with_secrets([secret])
}

fn object(key: &str, size: usize) -> StoredObject {
    StoredObject {
        key: BackupKey::new(key).unwrap(),
        size: size.max(1) as u64,
        sha256: "ab".repeat(32),
    }
}

fn s3() -> StorageTarget {
    StorageTarget::S3(S3Access {
        id: BackupDestinationId::generate(),
        location: S3Location {
            endpoint: "https://s3.example.com".into(),
            region: "auto".into(),
            bucket: "backups".into(),
            prefix: None,
            access_key_id: "AKID".into(),
            addressing: S3Addressing::Path,
        },
        secret_key: SecretValue::new("s3-secret"),
    })
}

impl Harness {
    fn new(engine: DatabaseEngine) -> Self {
        let harness = Self::idle(engine);
        harness.start();
        harness
    }

    /// Without the loop that runs jobs.
    fn idle(engine: DatabaseEngine) -> Self {
        let cipher = XChaChaCipher::new(MasterKey::generate().unwrap());
        let def = definition(&cipher, engine);
        let ops = OpLog::default();
        let instances = Arc::new(Instances(ServiceInstance {
            service_id: def.service.id,
            container: "live".into(),
            release_id: ReleaseId::generate(),
            image: def.service.image.clone(),
            updated_at: Timestamp::EPOCH,
        }));
        let manager = ServiceManager::new(
            Arc::new(FakeRuntime::new(Arc::clone(&ops))),
            Arc::new(FakeProxy::new(ops)),
            instances,
            ResourceNaming::default(),
        );
        let server = Arc::new(Server {
            state: Mutex::default(),
            gate: Semaphore::new(1_000),
        });
        let trailer: &[u8] = match engine {
            DatabaseEngine::Mysql | DatabaseEngine::Mariadb => b"\n-- Dump completed on 2026\n",
            _ => b"",
        };
        server
            .state
            .lock()
            .unwrap()
            .databases
            .insert("app".into(), [b"current contents", trailer].concat());
        let store = Memory::default();
        let reports = Arc::new(Reports::default());
        let jobs = Arc::new(Jobs::default());
        let runner = Arc::new(BackupRunner::new(
            manager.clone(),
            BackupPorts {
                exec: server.clone(),
                stores: Arc::new(store.clone()),
                jobs: jobs.clone(),
                reporter: reports.clone(),
                cipher: Arc::new(cipher),
                workloads: Arc::new(FakeWorkloads(Mutex::new(vec![def.clone()]))),
                clock: Arc::new(ManualClock::new(Timestamp::from_millis(1_000))),
            },
        ));
        Self {
            server,
            store,
            reports,
            jobs,
            manager,
            runner,
            def,
            engine,
            shutdown: CancellationToken::new(),
        }
    }

    fn start(&self) {
        tokio::spawn(Arc::clone(&self.runner).run(self.shutdown.clone()));
    }

    fn server(&self) -> MutexGuard<'_, ServerState> {
        self.server.state.lock().unwrap()
    }

    fn fails(&self, what: &'static str, times: u32, said: &str) {
        self.server()
            .failures
            .push((what, times, false, said.to_owned()));
    }

    fn access(&self) -> DatabaseAccess {
        DatabaseAccess {
            engine: self.engine,
            database: Some(DatabaseIdent::new("app").unwrap()),
            username: DatabaseIdent::new("root").unwrap(),
            password_key: EnvKey::new("DB_PASSWORD").unwrap(),
        }
    }

    fn run_request(&self, key: &str) -> RunBackup {
        RunBackup {
            id: BackupId::generate(),
            access: self.access(),
            key: BackupKey::new(key).unwrap(),
            target: s3(),
            previous_size: None,
        }
    }

    /// A stored backup and the request to restore it.
    fn restore_request(&self, safety: bool) -> RestoreBackup {
        self.store
            .state()
            .objects
            .insert("a/b.gz".into(), b"restored contents".to_vec());
        RestoreBackup {
            id: BackupId::generate(),
            access: self.access(),
            object: object("a/b.gz", 17),
            source: s3(),
            safety: safety.then(|| SafetyTarget {
                id: BackupId::generate(),
                key: BackupKey::new("a/safety.gz").unwrap(),
            }),
        }
    }

    async fn finished(&self, id: BackupId) -> BackupJobRecord {
        tokio::time::timeout(Duration::from_hours(24), async {
            loop {
                if let Some(record) = self.jobs.get(id).await.unwrap()
                    && record.job.status.is_terminal()
                {
                    // Let the last report go out.
                    tokio::time::sleep(Duration::from_millis(1)).await;
                    return record;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the job did not finish")
    }

    async fn back_up(&self) -> BackupJobRecord {
        let run = self.run_request("a/new.gz");
        let id = run.id;
        self.runner.back_up(self.def.clone(), run).await.unwrap();
        self.finished(id).await
    }

    async fn restore(&self, safety: bool) -> BackupJobRecord {
        let restore = self.restore_request(safety);
        let id = restore.id;
        self.runner
            .restore(self.def.clone(), restore)
            .await
            .unwrap();
        self.finished(id).await
    }

    fn live(&self) -> Option<Vec<u8>> {
        self.server().databases.get("app").cloned()
    }

    /// The live database is as it was, open, and alone.
    fn assert_untouched(&self) {
        let server = self.server();
        assert_eq!(server.databases.keys().collect::<Vec<_>>(), ["app"]);
        assert!(server.databases["app"].starts_with(b"current contents"));
        assert!(server.closed.is_empty());
    }
}

fn error(record: &BackupJobRecord) -> &str {
    assert_eq!(record.job.status, JobStatus::Failed);
    record.job.error.as_deref().unwrap()
}

// --- Backups --------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn every_engine_is_dumped_and_every_change_reported() {
    for engine in DatabaseEngine::ALL {
        let h = Harness::new(engine);
        let record = h.back_up().await;
        assert_eq!(record.job.error, None, "{engine}");
        let stored = h.store.state().objects["a/new.gz"].clone();
        assert!(stored.starts_with(b"current contents"), "{engine}");
        assert_eq!(record.job.object.unwrap().key.as_str(), "a/new.gz");
        assert_eq!(record.upload, None);
        let seen: Vec<_> = h
            .reports
            .jobs
            .lock()
            .unwrap()
            .iter()
            .map(|j| (j.status, j.phase))
            .collect();
        assert_eq!(
            seen,
            [
                (JobStatus::Queued, None),
                (JobStatus::Running, Some(JobPhase::Dumping)),
                (JobStatus::Succeeded, Some(JobPhase::Dumping)),
            ]
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_bad_dump_is_discarded_and_explained() {
    type Break = fn(&mut ServerState);
    let cases: [(DatabaseEngine, Break, &str); 5] = [
        (
            DatabaseEngine::Postgres,
            |s| {
                s.failures
                    .push(("pg_dump", 1, false, format!("password {PASSWORD} is wrong")));
            },
            "`pg_dump` failed with exit code 1: password *** is wrong",
        ),
        (
            DatabaseEngine::Postgres,
            |s| s.dump = Some(vec![]),
            "the dump is empty",
        ),
        (
            DatabaseEngine::Postgres,
            |s| s.cut = true,
            "the output of the program was cut",
        ),
        (
            DatabaseEngine::Mysql,
            |s| s.dump = Some(b"INSERT INTO".to_vec()),
            "the dump was cut: its last line is missing",
        ),
        (
            DatabaseEngine::Mariadb,
            |s| s.stopped = true,
            "service `db` is not running: start it first",
        ),
    ];
    for (engine, break_it, expected) in cases {
        let h = Harness::new(engine);
        break_it(&mut h.server());
        let record = h.back_up().await;
        assert_eq!(error(&record), expected);
        assert_eq!(record.job.object, None);
        assert_eq!(record.upload, None);
        assert!(h.store.state().objects.is_empty());
        assert_eq!(h.store.state().aborted, ["a/new.gz"]);
    }
}

#[tokio::test(start_paused = true)]
async fn a_store_that_refuses_fails_the_job() {
    let h = Harness::new(DatabaseEngine::Postgres);
    h.store.state().begin_error = Some(StoreError::NoSpace("1 MiB free".into()));
    let record = h.back_up().await;
    assert_eq!(error(&record), "not enough disk space: 1 MiB free");
    assert!(h.server().log.is_empty(), "nothing was dumped");
}

#[tokio::test(start_paused = true)]
async fn a_repeated_command_starts_one_job() {
    let h = Harness::new(DatabaseEngine::Postgres);
    let run = h.run_request("a/new.gz");
    for _ in 0..3 {
        h.runner.back_up(h.def.clone(), run.clone()).await.unwrap();
    }
    h.finished(run.id).await;
    h.runner.back_up(h.def.clone(), run).await.unwrap();
    tokio::time::sleep(Duration::from_mins(5)).await;
    assert_eq!(h.server().log, ["pg_dump"]);
}

#[tokio::test(start_paused = true)]
async fn invalid_requests_are_refused_at_once() {
    let h = Harness::new(DatabaseEngine::Postgres);
    let mut run = h.run_request("a/new.gz");
    run.access.password_key = EnvKey::new("OTHER").unwrap();
    assert!(matches!(
        h.runner.back_up(h.def.clone(), run).await,
        Err(AgentError::Invalid(_))
    ));
    let mut restore = h.restore_request(true);
    restore.object.sha256 = "x".into();
    assert!(matches!(
        h.runner.restore(h.def.clone(), restore).await,
        Err(AgentError::Invalid(_))
    ));
    assert_eq!(h.jobs.unfinished().await.unwrap(), []);
}

#[tokio::test(start_paused = true)]
async fn a_job_ends_after_six_hours() {
    let h = Harness::new(DatabaseEngine::Postgres);
    // The program never answers.
    h.server.gate.forget_permits(1_000);
    let start = Instant::now();
    let record = h.back_up().await;
    assert_eq!(error(&record), "it took more than 6 hours");
    assert!(start.elapsed() >= Duration::from_hours(6));
    assert_eq!(h.store.state().aborted, ["a/new.gz"]);
    // It was reported every hour meanwhile.
    let reports = h.reports.jobs.lock().unwrap().len();
    assert!(reports >= 3 + 5, "{reports}");
}

#[tokio::test(start_paused = true)]
async fn reports_are_tried_again() {
    let h = Harness::new(DatabaseEngine::Postgres);
    *h.reports.failures.lock().unwrap() = 3;
    h.back_up().await;
    let last = h.reports.jobs.lock().unwrap().last().unwrap().status;
    assert_eq!(last, JobStatus::Succeeded);
}

#[tokio::test(start_paused = true)]
async fn jobs_and_deployments_of_a_service_exclude_each_other() {
    let h = Harness::new(DatabaseEngine::Postgres);
    let service = h.def.service.id;
    let deploying = h.manager.try_begin_deploy(&h.def).unwrap();
    let run = h.run_request("a/new.gz");
    h.runner.back_up(h.def.clone(), run.clone()).await.unwrap();
    tokio::time::sleep(Duration::from_mins(5)).await;
    assert!(h.server().log.is_empty(), "it waits for the deployment");

    h.server.gate.forget_permits(1_000);
    drop(deploying);
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(h.manager.has_job(service));
    assert!(h.manager.try_begin_deploy(&h.def).is_none());

    h.server.gate.add_permits(1_000);
    h.finished(run.id).await;
    assert!(!h.manager.has_job(service));
    assert!(h.manager.try_begin_deploy(&h.def).is_some());
}

// --- Restores -------------------------------------------------------------

#[tokio::test(start_paused = true)]
async fn postgres_is_restored_beside_the_live_database_and_swapped() {
    let h = Harness::new(DatabaseEngine::Postgres);
    let record = h.restore(true).await;
    assert_eq!(record.job.error, None);
    assert_eq!(h.live().unwrap(), b"restored contents");
    {
        let server = h.server();
        assert_eq!(server.databases.len(), 1, "no temporary database is left");
        assert!(server.closed.is_empty());
    }
    assert!(!record.needs_cleanup);
    let safety = record.job.safety.unwrap();
    assert_eq!(safety.object.key.as_str(), "a/safety.gz");
    assert_eq!(
        h.store.state().objects["a/safety.gz"],
        b"current contents",
        "taken before the restore"
    );
    let phases: Vec<_> = h
        .reports
        .jobs
        .lock()
        .unwrap()
        .iter()
        .filter_map(|j| j.phase)
        .collect();
    assert_eq!(
        phases,
        [
            JobPhase::Verifying,
            JobPhase::SafetyBackup,
            JobPhase::Restoring,
            JobPhase::Swapping,
            JobPhase::Swapping
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn postgres_is_untouched_when_a_restore_fails() {
    for step in [
        "CREATE DATABASE",
        "pg_restore",
        "ALLOW_CONNECTIONS false",
        "BEGIN",
    ] {
        let h = Harness::new(DatabaseEngine::Postgres);
        h.fails(step, 100, "no room");
        let record = h.restore(true).await;
        let error = error(&record);
        assert!(error.contains("no room"), "{step}: {error}");
        assert!(
            error.ends_with("The live database was not touched"),
            "{step}: {error}"
        );
        h.assert_untouched();
        assert!(!record.needs_cleanup, "{step}");
        assert!(record.job.safety.is_some(), "the safety backup is kept");
    }
}

#[tokio::test(start_paused = true)]
async fn a_swap_whose_answer_is_lost_still_counts() {
    let h = Harness::new(DatabaseEngine::Postgres);
    h.server()
        .failures
        .push(("BEGIN", 1, true, "connection lost".into()));
    let record = h.restore(false).await;
    assert_eq!(record.job.error, None);
    assert_eq!(h.live().unwrap(), b"restored contents");
    assert_eq!(h.server().databases.len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_missing_postgres_database_is_created_without_a_safety_backup() {
    let h = Harness::new(DatabaseEngine::Postgres);
    h.server().databases.clear();
    let record = h.restore(true).await;
    assert_eq!(record.job.error, None);
    assert_eq!(h.live().unwrap(), b"restored contents");
    assert_eq!(h.server().databases.len(), 1);
    assert_eq!(record.job.safety, None, "there was nothing to save");

    let h = Harness::new(DatabaseEngine::Postgres);
    h.server().databases.clear();
    h.fails("pg_restore", 1, "bad archive");
    let record = h.restore(true).await;
    assert!(error(&record).contains("bad archive"));
    assert!(h.server().databases.is_empty());
}

#[tokio::test(start_paused = true)]
async fn nothing_is_restored_without_a_good_copy_and_a_safety_backup() {
    for engine in DatabaseEngine::ALL {
        // The stored backup is damaged.
        let h = Harness::new(engine);
        h.store.state().fetch_error = Some(StoreError::Damaged("its SHA-256 differs".into()));
        let record = h.restore(true).await;
        assert!(error(&record).contains("SHA-256"), "{engine}");
        h.assert_untouched();
        assert!(h.server().log.is_empty(), "the database was not asked");

        // The safety backup fails.
        let h = Harness::new(engine);
        h.fails("dump", 1, "broken pipe");
        let record = h.restore(true).await;
        assert!(
            error(&record).starts_with("the safety backup failed, so nothing was restored"),
            "{engine}: {}",
            error(&record)
        );
        h.assert_untouched();
        assert_eq!(record.job.safety, None);

        // The server cannot tell whether there is something to save.
        if engine != DatabaseEngine::Mongodb {
            let h = Harness::new(engine);
            h.fails("SELECT", 1, "too many connections");
            let record = h.restore(true).await;
            assert!(error(&record).contains("too many connections"));
            h.assert_untouched();
        }
    }
}

#[tokio::test(start_paused = true)]
async fn mysql_and_mariadb_are_replaced_and_a_failure_names_the_safety_backup() {
    for engine in [DatabaseEngine::Mysql, DatabaseEngine::Mariadb] {
        let h = Harness::new(engine);
        let record = h.restore(true).await;
        assert_eq!(record.job.error, None);
        assert_eq!(h.live().unwrap(), b"restored contents");

        let client = if engine == DatabaseEngine::Mysql {
            "mysql"
        } else {
            "mariadb"
        };
        let h = Harness::new(engine);
        // The dump and the queries work; the load does not.
        h.server().dump = Some(b"x\n-- Dump completed\n".to_vec());
        h.server()
            .failures
            .push(("DROP DATABASE", 1, true, "lost connection".into()));
        let record = h.restore(true).await;
        let safety = record.job.safety.clone().unwrap();
        let said = error(&record);
        assert!(said.contains("The database `app` is incomplete"), "{said}");
        assert!(said.contains(&safety.id.to_string()), "{said}");
        assert!(h.store.state().objects.contains_key("a/safety.gz"));

        let h = Harness::new(engine);
        h.fails(client, 1, "syntax error");
        let record = h.restore(false).await;
        let error = error(&record);
        assert!(error.contains("syntax error"), "{error}");
        assert!(error.contains("no safety backup was made"), "{error}");
    }
}

#[tokio::test(start_paused = true)]
async fn mongodb_says_that_collections_may_be_mixed_after_a_failure() {
    let h = Harness::new(DatabaseEngine::Mongodb);
    assert_eq!(h.restore(true).await.job.error, None);
    let h = Harness::new(DatabaseEngine::Mongodb);
    h.fails("mongorestore", 1, "bad document");
    let record = h.restore(true).await;
    let error = error(&record);
    assert!(
        error.contains("Some collections may be replaced"),
        "{error}"
    );
    assert!(error.contains("restore the safety backup"), "{error}");
}

// --- Crashes --------------------------------------------------------------

fn interrupted(h: &Harness, kind: JobKind, phase: JobPhase) -> BackupJobRecord {
    let mut job = BackupJob::queued(
        BackupId::generate(),
        h.def.service.id,
        kind,
        Timestamp::EPOCH,
    );
    job.enter(phase, Timestamp::EPOCH);
    BackupJobRecord {
        job,
        access: h.access(),
        destination: DestinationRef::Local,
        upload: None,
        needs_cleanup: false,
    }
}

#[tokio::test(start_paused = true)]
async fn interrupted_jobs_fail_at_startup_saying_how_the_database_is() {
    for (engine, kind, phase, expected) in [
        (
            DatabaseEngine::Postgres,
            JobKind::Backup,
            JobPhase::Dumping,
            "the agent restarted during this job",
        ),
        (
            DatabaseEngine::Mysql,
            JobKind::Restore,
            JobPhase::SafetyBackup,
            "nothing was restored",
        ),
        (
            DatabaseEngine::Postgres,
            JobKind::Restore,
            JobPhase::Restoring,
            "the database was not touched",
        ),
        (
            DatabaseEngine::Postgres,
            JobKind::Restore,
            JobPhase::Swapping,
            "either as it was or completely restored",
        ),
        (
            DatabaseEngine::Mariadb,
            JobKind::Restore,
            JobPhase::Restoring,
            "the database is incomplete: no safety backup was made",
        ),
        (
            DatabaseEngine::Mongodb,
            JobKind::Restore,
            JobPhase::Restoring,
            "some collections may be replaced",
        ),
    ] {
        let h = Harness::idle(engine);
        let record = interrupted(&h, kind, phase);
        h.jobs.insert(&record).await.unwrap();
        h.jobs.update(&record).await.unwrap();
        assert_eq!(h.runner.recover().await.unwrap(), 1);
        let record = h.jobs.get(record.job.id).await.unwrap().unwrap();
        assert!(error(&record).contains(expected), "{}", error(&record));
        assert_eq!(h.reports.jobs.lock().unwrap().len(), 1);
        assert!(h.store.state().cleaned);
        assert_eq!(h.runner.recover().await.unwrap(), 0);
    }
}

#[tokio::test(start_paused = true)]
async fn an_interrupted_postgres_restore_is_tidied_up_whatever_its_state() {
    // Before the swap: the new database goes, the live one opens again.
    // After it: the old one goes and the restored one stays.
    for swapped in [false, true] {
        let h = Harness::idle(DatabaseEngine::Postgres);
        let mut record = interrupted(&h, JobKind::Restore, JobPhase::Swapping);
        record.needs_cleanup = true;
        h.jobs.insert(&record).await.unwrap();
        h.jobs.update(&record).await.unwrap();
        let names = engine::Swap::new("app", record.job.id);
        let (live, other) = if swapped {
            ("restored contents", names.old.clone())
        } else {
            ("current contents", names.new.clone())
        };
        {
            let mut server = h.server();
            server.databases.insert("app".into(), live.into());
            server.databases.insert(other, b"other".to_vec());
            if !swapped {
                server.closed.insert("app".into());
            }
            // The database is not up yet.
            server.stopped = true;
        }
        h.runner.recover().await.unwrap();
        h.start();
        tokio::time::sleep(Duration::from_secs(90)).await;
        assert_eq!(h.jobs.needing_cleanup().await.unwrap().len(), 1);

        h.server().stopped = false;
        tokio::time::sleep(Duration::from_secs(90)).await;
        assert_eq!(h.jobs.needing_cleanup().await.unwrap(), []);
        assert_eq!(h.live().unwrap(), live.as_bytes());
        assert_eq!(h.server().databases.len(), 1);
        assert!(h.server().closed.is_empty());
    }
}

#[tokio::test(start_paused = true)]
async fn an_upload_left_behind_is_aborted_by_the_next_job_of_its_destination() {
    let h = Harness::new(DatabaseEngine::Postgres);
    h.server().cut = true;
    h.store.state().abort_fails = true;
    let mut first = h.run_request("a/first.gz");
    let target = first.target.clone();
    first.id = BackupId::generate();
    let id = first.id;
    h.runner.back_up(h.def.clone(), first).await.unwrap();
    let record = h.finished(id).await;
    assert!(record.upload.is_some());

    h.server().cut = false;
    h.store.state().abort_fails = false;
    // Another destination has other credentials.
    h.back_up().await;
    assert_eq!(h.store.state().aborted.len(), 0);
    let mut next = h.run_request("a/next.gz");
    next.target = target;
    let next_id = next.id;
    h.runner.back_up(h.def.clone(), next).await.unwrap();
    h.finished(next_id).await;
    assert_eq!(h.store.state().aborted, ["a/first.gz"]);
    assert_eq!(h.jobs.get(id).await.unwrap().unwrap().upload, None);
}

#[tokio::test(start_paused = true)]
async fn deleting_goes_through_the_destination() {
    let h = Harness::idle(DatabaseEngine::Postgres);
    h.restore_request(false);
    let delete = DeleteBackup {
        key: BackupKey::new("a/b.gz").unwrap(),
        target: StorageTarget::Local,
    };
    h.runner.delete(delete.clone()).await.unwrap();
    h.runner.delete(delete).await.unwrap();
    assert!(h.store.state().objects.is_empty());
}
