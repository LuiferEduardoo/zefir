//! Backups and restores of real databases, at the versions of the catalog.
//!
//! Run with `cargo test -p zefir-agent --test backup_e2e -- --ignored`. Every
//! resource is scoped to a `zefir-test-*` prefix and labeled
//! `dev.zefir.test=true`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::io::{Read as _, Write as _};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use bollard::query_parameters::InspectContainerOptions;
use flate2::Compression;
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use futures_util::TryStreamExt as _;
use sha2::{Digest as _, Sha256};
use tokio_util::sync::CancellationToken;
use zefir_adapters::backup::{NodeBackupStores, S3Store};
use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{self, Schema, SqliteBackupJobRepository, SqliteInstanceRepository};
use zefir_adapters::test_support::TestScope;
use zefir_agent::backup::{BackupPorts, BackupReporter, BackupRunner};
use zefir_agent::testing::{FakeProxy, FakeWorkloads, OpLog};
use zefir_agent::{AgentError, ServiceDefinition, ServiceManager};
use zefir_domain::backup::{
    BackupJob, BackupKey, DatabaseAccess, DatabaseEngine, DatabaseIdent, JobStatus, RestoreBackup,
    RunBackup, S3Access, S3Addressing, S3Location, SafetyTarget, StorageTarget, StoredObject,
};
use zefir_domain::ports::{
    BackupJobRepository as _, BackupStore, BackupStores, ContainerExec as _, ContainerRuntime as _,
    ContainerSpec, ExecEvent, ExecSpec, InstanceRepository as _, Labels, ManualClock,
    NetworkAttachment, NetworkSpec, PortProtocol, PublishedPort, RestartPolicy, SecretCipher as _,
    StoreError,
};
use zefir_domain::{
    BackupDestinationId, BackupId, ContainerPath, EnvKey, EnvVars, ImageRef, Project, ProjectId,
    ProjectName, ReleaseId, Secret, SecretId, SecretRef, SecretScope, SecretValue, Service,
    ServiceId, ServiceInstance, ServiceName, Timestamp, Volume, VolumeName, VolumeSource,
};

/// Characters that break naive quoting in a shell or an option file.
const PASSWORD: &str = "p\"a#$s w;%d";
/// The entrypoint of the `MySQL` image itself fails with a `"`.
const MYSQL_PASSWORD: &str = "pa#$s w;%d";
const MINIO: &str = "minio/minio:RELEASE.2025-04-22T22-12-26Z";
const TIMEOUT: Duration = Duration::from_mins(4);

/// How to run and to ask one engine.
struct Engine {
    kind: DatabaseEngine,
    image: &'static str,
    username: &'static str,
    password_key: &'static str,
    password: &'static str,
    env: &'static [(&'static str, &'static str)],
    data: &'static [&'static str],
    /// A shell command that runs the script in `$S` on the `app` database
    /// over TCP: during their first start the images run a private server
    /// that only listens on the socket.
    client: &'static str,
    /// Fills the database.
    fill: &'static str,
    /// Changes everything `fill` made and adds something new.
    change: &'static str,
    /// Prints the whole contents.
    show: &'static str,
}

const POSTGRES: Engine = Engine {
    kind: DatabaseEngine::Postgres,
    image: "postgres:18.7-trixie",
    username: "app",
    password_key: "POSTGRES_PASSWORD",
    password: PASSWORD,
    env: &[("POSTGRES_USER", "app"), ("POSTGRES_DB", "app")],
    data: &["/var/lib/postgresql"],
    client: "PGPASSWORD=$POSTGRES_PASSWORD psql -h 127.0.0.1 -U app -d app -X -q -A -t -v ON_ERROR_STOP=1 -c \"$S\"",
    fill: "CREATE TABLE notes (id serial PRIMARY KEY, body text, raw bytea); \
           INSERT INTO notes (body, raw) SELECT 'ñandú ' || g, decode(md5(g::text), 'hex') FROM generate_series(1, 20000) g; \
           CREATE VIEW total AS SELECT count(*) FROM notes; \
           CREATE FUNCTION twice(i int) RETURNS int LANGUAGE sql AS 'SELECT i * 2'",
    change: "UPDATE notes SET body = 'changed' WHERE id < 100; DELETE FROM notes WHERE id > 10000; \
             DROP FUNCTION twice(int); CREATE TABLE later (id int)",
    show: "SELECT md5(string_agg(id || body || encode(raw, 'hex'), ',' ORDER BY id)) FROM notes; \
           SELECT string_agg(relname, ',' ORDER BY relname) FROM pg_class WHERE relnamespace = 'public'::regnamespace; \
           SELECT count(*) FROM pg_proc WHERE proname = 'twice'; SELECT nextval('notes_id_seq') > 20000",
};

const MYSQL: Engine = Engine {
    kind: DatabaseEngine::Mysql,
    image: "mysql:9.7.4",
    username: "root",
    password_key: "MYSQL_ROOT_PASSWORD",
    password: MYSQL_PASSWORD,
    env: &[("MYSQL_DATABASE", "app")],
    data: &["/var/lib/mysql"],
    client: "MYSQL_PWD=$MYSQL_ROOT_PASSWORD mysql -h 127.0.0.1 -u root -N --default-character-set=utf8mb4 app -e \"$S\"",
    fill: SQL_FILL,
    change: SQL_CHANGE,
    show: SQL_SHOW,
};

const MARIADB: Engine = Engine {
    kind: DatabaseEngine::Mariadb,
    image: "mariadb:12.3.4-noble",
    username: "root",
    password_key: "MARIADB_ROOT_PASSWORD",
    password: PASSWORD,
    env: &[("MARIADB_DATABASE", "app")],
    data: &["/var/lib/mysql"],
    client: "MYSQL_PWD=$MARIADB_ROOT_PASSWORD mariadb -h 127.0.0.1 -u root -N --default-character-set=utf8mb4 app -e \"$S\"",
    fill: SQL_FILL,
    change: SQL_CHANGE,
    show: SQL_SHOW,
};

const SQL_FILL: &str = "CREATE TABLE notes (id int AUTO_INCREMENT PRIMARY KEY, body text, raw blob); \
    INSERT INTO notes (body, raw) VALUES ('ñandú', UNHEX('00FF0A0D1A5C27')), ('two', UNHEX('00')); \
    INSERT INTO notes (body, raw) SELECT a.body, a.raw FROM notes a, notes b, notes c; \
    INSERT INTO notes (body, raw) SELECT a.body, a.raw FROM notes a, notes b, notes c; \
    CREATE TABLE log (id int); CREATE TRIGGER audit AFTER INSERT ON notes FOR EACH ROW INSERT INTO log VALUES (NEW.id); \
    CREATE FUNCTION twice(i int) RETURNS int DETERMINISTIC RETURN i * 2; \
    CREATE EVENT nightly ON SCHEDULE EVERY 1 DAY DO DELETE FROM log";
const SQL_CHANGE: &str = "UPDATE notes SET body = 'changed'; DELETE FROM notes WHERE id > 100; \
    DROP TRIGGER audit; DROP FUNCTION twice; DROP EVENT nightly; CREATE TABLE later (id int)";
const SQL_SHOW: &str = "SELECT COUNT(*), SUM(CRC32(CONCAT(id, body, HEX(raw)))) FROM notes; SHOW TABLES; \
    SELECT TRIGGER_NAME FROM information_schema.TRIGGERS WHERE TRIGGER_SCHEMA = 'app'; \
    SELECT ROUTINE_NAME FROM information_schema.ROUTINES WHERE ROUTINE_SCHEMA = 'app'; \
    SELECT EVENT_NAME FROM information_schema.EVENTS WHERE EVENT_SCHEMA = 'app'";

const MONGODB: Engine = Engine {
    kind: DatabaseEngine::Mongodb,
    image: "mongo:9.0.9-resolute",
    username: "admin",
    password_key: "MONGO_INITDB_ROOT_PASSWORD",
    password: PASSWORD,
    env: &[("MONGO_INITDB_ROOT_USERNAME", "admin")],
    data: &["/data/db", "/data/configdb"],
    client: "mongosh --quiet --host 127.0.0.1 -u admin -p \"$MONGO_INITDB_ROOT_PASSWORD\" --authenticationDatabase admin app --eval \"$S\"",
    fill: "db.notes.insertMany([...Array(5000).keys()].map(i => ({_id: i, body: 'ñandú ' + i, raw: new BinData(0, 'AP8K')}))); \
           db.notes.createIndex({body: 1}); db.other.insertOne({_id: 1})",
    change: "db.notes.updateMany({_id: {$lt: 100}}, {$set: {body: 'changed'}}); \
             db.notes.deleteMany({_id: {$gt: 1000}}); db.notes.dropIndexes(); db.other.drop()",
    show: "print(EJSON.stringify([db.notes.countDocuments(), db.notes.find({_id: {$lt: 5}}).toArray(), \
           db.notes.getIndexes().length, db.getCollectionNames().sort()]))",
};

/// The node's stores, with S3 over plain HTTP to a local server.
struct Stores {
    node: NodeBackupStores,
    s3: Option<(String, PathBuf)>,
}

#[async_trait]
impl BackupStores for Stores {
    fn open(&self, target: &StorageTarget) -> Result<Arc<dyn BackupStore>, StoreError> {
        match (target, &self.s3) {
            (StorageTarget::S3(access), Some((endpoint, spool))) => Ok(Arc::new(
                S3Store::insecure_for_tests(access, endpoint, spool)?,
            )),
            _ => self.node.open(target),
        }
    }

    async fn clean_partial_files(&self) -> Result<(), StoreError> {
        self.node.clean_partial_files().await
    }
}

#[derive(Default)]
struct Reports(Mutex<Vec<BackupJob>>);

#[async_trait]
impl BackupReporter for Reports {
    async fn report(&self, job: &BackupJob) -> Result<(), AgentError> {
        self.0.lock().unwrap().push(job.clone());
        Ok(())
    }
}

struct Node<'a> {
    scope: &'a TestScope,
    engine: &'a Engine,
    container: String,
    dir: tempfile::TempDir,
    def: ServiceDefinition,
    jobs: Arc<SqliteBackupJobRepository>,
    reports: Arc<Reports>,
    runner: Arc<BackupRunner>,
    target: StorageTarget,
    shutdown: CancellationToken,
}

impl Drop for Node<'_> {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

async fn network(scope: &TestScope) -> NetworkAttachment {
    let network = scope.name("net");
    scope
        .runtime
        .ensure_network(&NetworkSpec {
            name: network.clone(),
            internal: false,
            labels: Labels::new(),
        })
        .await
        .unwrap();
    NetworkAttachment {
        network,
        aliases: vec![],
    }
}

fn env(pairs: &[(&str, &str)]) -> EnvVars {
    let mut env = EnvVars::new();
    for (key, value) in pairs {
        env.insert(EnvKey::new(*key).unwrap(), *value);
    }
    env
}

/// Starts a container whose data lives in volumes of this run.
async fn start(
    scope: &TestScope,
    name: &str,
    image: &str,
    env: EnvVars,
    data: &[&str],
    cmd: Option<Vec<String>>,
    published_ports: Vec<PublishedPort>,
) -> String {
    scope.ensure_image(image).await;
    let container = scope.name(name);
    let volumes = data
        .iter()
        .enumerate()
        .map(|(i, target)| Volume {
            source: VolumeSource::Named(
                VolumeName::new(scope.name(&format!("{name}-{i}"))).unwrap(),
            ),
            target: ContainerPath::new(*target).unwrap(),
            read_only: false,
        })
        .collect();
    scope
        .runtime
        .create_container(&ContainerSpec {
            name: container.clone(),
            image: ImageRef::new(image).unwrap(),
            cmd,
            env,
            labels: Labels::new(),
            networks: vec![network(scope).await],
            published_ports,
            mounts: vec![],
            volumes,
            restart_policy: RestartPolicy::No,
            stop_grace: Duration::from_secs(5),
            memory_limit_bytes: Some(1024 * 1024 * 1024),
        })
        .await
        .unwrap();
    scope.runtime.start_container(&container).await.unwrap();
    container
}

/// Runs a shell command with `$S` set.
async fn shell(
    scope: &TestScope,
    container: &str,
    command: &str,
    script: &str,
) -> Result<String, String> {
    let spec = ExecSpec {
        argv: vec!["sh".into(), "-c".into(), command.into()],
        env: vec![("S".into(), SecretValue::new(script))],
    };
    let output = scope.runtime.exec(container, spec, None).await;
    let events: Vec<ExecEvent> = output
        .map_err(|e| e.to_string())?
        .try_collect()
        .await
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for event in events {
        match event {
            ExecEvent::Stdout(bytes) => out.extend(bytes),
            ExecEvent::Exited { code: 0, .. } => {}
            ExecEvent::Exited { code, stderr } => return Err(format!("{code}: {stderr}")),
        }
    }
    Ok(String::from_utf8(out).unwrap().trim().to_owned())
}

async fn eventually(scope: &TestScope, container: &str, command: &str, script: &str) -> String {
    let start = std::time::Instant::now();
    loop {
        match shell(scope, container, command, script).await {
            Ok(out) => return out,
            Err(err) => assert!(start.elapsed() < TIMEOUT, "{container}: {err}"),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
}

impl<'a> Node<'a> {
    async fn new(scope: &'a TestScope, engine: &'a Engine) -> Self {
        Self::with_s3(scope, engine, None).await
    }

    async fn with_s3(
        scope: &'a TestScope,
        engine: &'a Engine,
        s3: Option<(String, S3Access)>,
    ) -> Self {
        let mut vars = engine.env.to_vec();
        vars.push((engine.password_key, engine.password));
        let container = start(
            scope,
            "db",
            engine.image,
            env(&vars),
            engine.data,
            None,
            vec![],
        )
        .await;
        let ping = if engine.kind == DatabaseEngine::Mongodb {
            "db.runCommand({ping: 1}).ok"
        } else {
            "SELECT 1"
        };
        eventually(scope, &container, engine.client, ping).await;

        let cipher = XChaChaCipher::new(MasterKey::generate().unwrap());
        let project = Project::new(
            ProjectId::generate(),
            ProjectName::new("shop").unwrap(),
            Timestamp::EPOCH,
        );
        let mut service = Service::new(
            ServiceId::generate(),
            project.id,
            ServiceName::new("db").unwrap(),
            ImageRef::new(engine.image).unwrap(),
            Timestamp::EPOCH,
        );
        let key = EnvKey::new(engine.password_key).unwrap();
        service.secrets.push(SecretRef { key: key.clone() });
        let secret_scope = SecretScope::Service(service.id);
        let secret = Secret {
            id: SecretId::generate(),
            scope: secret_scope,
            key: key.clone(),
            sealed: cipher
                .seal(
                    &SecretValue::new(engine.password),
                    &secret_scope.associated_data(&key),
                )
                .unwrap(),
            created_at: Timestamp::EPOCH,
            updated_at: Timestamp::EPOCH,
        };
        let def = ServiceDefinition::new(project, service).with_secrets([secret]);

        let db = sqlite::open_in_memory(Schema::Agent).await.unwrap();
        let instances = SqliteInstanceRepository::new(db.clone());
        instances
            .put(&ServiceInstance {
                service_id: def.service.id,
                container: container.clone(),
                release_id: ReleaseId::generate(),
                image: def.service.image.clone(),
                updated_at: Timestamp::EPOCH,
            })
            .await
            .unwrap();
        let manager = ServiceManager::new(
            Arc::new(scope.runtime.clone()),
            Arc::new(FakeProxy::new(OpLog::default())),
            Arc::new(instances),
            scope.naming.clone(),
        );
        let dir = tempfile::tempdir().unwrap();
        let (target, s3) = match s3 {
            Some((endpoint, access)) => (
                StorageTarget::S3(access),
                Some((endpoint, dir.path().join(".restore"))),
            ),
            None => (StorageTarget::Local, None),
        };
        let jobs = Arc::new(SqliteBackupJobRepository::new(db));
        let reports = Arc::new(Reports::default());
        let runner = Arc::new(BackupRunner::new(
            manager,
            BackupPorts {
                exec: Arc::new(scope.runtime.clone()),
                stores: Arc::new(Stores {
                    node: NodeBackupStores::new(dir.path()),
                    s3,
                }),
                jobs: jobs.clone(),
                reporter: reports.clone(),
                cipher: Arc::new(cipher),
                workloads: Arc::new(FakeWorkloads(Mutex::new(vec![def.clone()]))),
                clock: Arc::new(ManualClock::new(Timestamp::from_millis(1_000))),
            },
        ));
        let shutdown = CancellationToken::new();
        tokio::spawn(Arc::clone(&runner).run(shutdown.clone()));
        Self {
            scope,
            engine,
            container,
            dir,
            def,
            jobs,
            reports,
            runner,
            target,
            shutdown,
        }
    }

    async fn query(&self, script: &str) -> String {
        shell(self.scope, &self.container, self.engine.client, script)
            .await
            .unwrap()
    }

    fn access(&self) -> DatabaseAccess {
        DatabaseAccess {
            engine: self.engine.kind,
            database: Some(DatabaseIdent::new("app").unwrap()),
            username: DatabaseIdent::new(self.engine.username).unwrap(),
            password_key: EnvKey::new(self.engine.password_key).unwrap(),
        }
    }

    async fn finished(&self, id: BackupId) -> BackupJob {
        let start = std::time::Instant::now();
        loop {
            let job = self.jobs.get(id).await.unwrap().unwrap().job;
            if job.status.is_terminal() {
                return job;
            }
            assert!(start.elapsed() < TIMEOUT, "still {:?}", job.phase);
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    }

    async fn back_up(&self, key: &str) -> StoredObject {
        let id = BackupId::generate();
        self.runner
            .back_up(
                self.def.clone(),
                RunBackup {
                    id,
                    access: self.access(),
                    key: BackupKey::new(key).unwrap(),
                    target: self.target.clone(),
                    previous_size: None,
                },
            )
            .await
            .unwrap();
        let job = self.finished(id).await;
        assert_eq!(job.error, None);
        job.object.unwrap()
    }

    /// Restores `object`; `safety` is the key of the safety backup.
    async fn restore(&self, object: &StoredObject, safety: Option<&str>) -> BackupJob {
        let id = BackupId::generate();
        self.runner
            .restore(
                self.def.clone(),
                RestoreBackup {
                    id,
                    access: self.access(),
                    object: object.clone(),
                    source: self.target.clone(),
                    safety: safety.map(|key| SafetyTarget {
                        id: BackupId::generate(),
                        key: BackupKey::new(key).unwrap(),
                    }),
                },
            )
            .await
            .unwrap();
        self.finished(id).await
    }

    fn path(&self, object: &StoredObject) -> PathBuf {
        self.dir.path().join(object.key.as_str())
    }

    /// Stores another dump, valid as a file, and describes it.
    fn store(&self, key: &str, dump: &[u8]) -> StoredObject {
        let mut gzip = GzEncoder::new(Vec::new(), Compression::fast());
        gzip.write_all(dump).unwrap();
        let bytes = gzip.finish().unwrap();
        std::fs::write(self.dir.path().join(key), &bytes).unwrap();
        StoredObject {
            key: BackupKey::new(key).unwrap(),
            size: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(&bytes)),
        }
    }

    fn dump(&self, object: &StoredObject) -> Vec<u8> {
        gunzip(&self.path(object))
    }

    async fn postgres_databases(&self) -> String {
        self.query("SELECT string_agg(datname, ',' ORDER BY datname) FROM pg_database WHERE datname NOT LIKE 'template%'")
            .await
    }

    /// The password is nowhere Docker or a report shows it.
    async fn assert_password_never_shown(&self) {
        let reports = format!("{:?}", self.reports.0.lock().unwrap());
        assert!(!reports.contains(self.engine.password));
        let inspect = self
            .scope
            .docker
            .inspect_container(&self.container, None::<InspectContainerOptions>)
            .await
            .unwrap();
        for id in inspect.exec_ids.unwrap_or_default() {
            let exec = self.scope.docker.inspect_exec(&id).await.unwrap();
            assert!(!format!("{exec:?}").contains(self.engine.password));
        }
    }
}

fn gunzip(path: &Path) -> Vec<u8> {
    let mut dump = Vec::new();
    GzDecoder::new(std::fs::File::open(path).unwrap())
        .read_to_end(&mut dump)
        .unwrap();
    dump
}

/// Backs up, changes everything, restores and compares; then restores the
/// safety backup, which brings the changes back. Returns the first backup.
async fn round_trip(node: &Node<'_>) -> StoredObject {
    let show = node.engine.show;
    node.query(node.engine.fill).await;
    let original = node.query(show).await;
    let backup = node.back_up("a/first.gz").await;

    node.query(node.engine.change).await;
    let changed = node.query(show).await;
    assert_ne!(changed, original);

    let job = node.restore(&backup, Some("a/safety.gz")).await;
    assert_eq!(job.error, None);
    assert_eq!(node.query(show).await, original, "{}", node.engine.kind);

    let safety = job.safety.unwrap();
    let job = node.restore(&safety.object, None).await;
    assert_eq!(job.error, None);
    let back = node.query(show).await;
    if node.engine.kind == DatabaseEngine::Mongodb {
        // It leaves collections the backup does not have: `other` stays.
        assert_ne!(back, original);
        assert!(back.contains("changed") && back.contains("other"), "{back}");
    } else {
        assert_eq!(back, changed);
    }
    node.assert_password_never_shown().await;
    backup
}

/// When the safety backup cannot be written, nothing changes.
async fn no_safety_no_restore(node: &Node<'_>, backup: &StoredObject) {
    assert_eq!(node.restore(backup, None).await.error, None);
    let before = node.query(node.engine.show).await;
    node.query(node.engine.change).await;
    let changed = node.query(node.engine.show).await;
    assert_ne!(before, changed);
    std::fs::write(node.dir.path().join("blocked"), "a file, not a directory").unwrap();
    let job = node.restore(backup, Some("blocked/safety.gz")).await;
    assert_eq!(job.status, JobStatus::Failed);
    let error = job.error.unwrap();
    assert!(
        error.starts_with("the safety backup failed, so nothing was restored"),
        "{error}"
    );
    assert_eq!(node.query(node.engine.show).await, changed);
}

/// A stored file that changed is noticed before the database is touched.
async fn corrupt_file(node: &Node<'_>) {
    let backup = node.back_up("a/corrupt.gz").await;
    let before = node.query(node.engine.show).await;
    let path = node.path(&backup);
    let good = std::fs::read(&path).unwrap();
    let mut flipped = good.clone();
    let middle = flipped.len() / 2;
    flipped[middle] ^= 1;
    for bad in [flipped, good[..good.len() - 9].to_vec()] {
        std::fs::write(&path, bad).unwrap();
        let job = node.restore(&backup, None).await;
        assert_eq!(job.status, JobStatus::Failed);
        assert_eq!(node.query(node.engine.show).await, before);
    }
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn postgres_round_trip_and_failures() {
    TestScope::new()
        .run(async |scope| {
            let node = Node::new(scope, &POSTGRES).await;
            let original = round_trip(&node).await;
            assert_eq!(node.postgres_databases().await, "app,postgres");

            // Clients that stay connected do not stop a restore.
            let backup = node.back_up("a/busy.gz").await;
            let busy = tokio::spawn({
                let (runtime, container) = (scope.runtime.clone(), node.container.clone());
                async move {
                    let spec = ExecSpec {
                        argv: ["sh", "-c", POSTGRES.client].map(String::from).to_vec(),
                        env: vec![("S".into(), SecretValue::new("SELECT pg_sleep(600)"))],
                    };
                    let output = runtime.exec(&container, spec, None).await.unwrap();
                    output.try_collect::<Vec<_>>().await
                }
            });
            tokio::time::sleep(Duration::from_secs(2)).await;
            let job = node.restore(&backup, None).await;
            assert_eq!(job.error, None);
            tokio::time::timeout(Duration::from_secs(30), busy)
                .await
                .expect("its connection was closed")
                .unwrap()
                .unwrap();

            corrupt_file(&node).await;
            // An archive that ends early but is a good file: the restore
            // program notices, in the new database.
            let before = node.query(node.engine.show).await;
            let whole = node.dump(&backup);
            for size in [whole.len() / 2, whole.len() - 100, 40] {
                let cut = node.store("a/cut.gz", &whole[..size]);
                let job = node.restore(&cut, Some("a/kept.gz")).await;
                let error = job.error.unwrap();
                assert!(error.contains("`pg_restore` failed"), "{size}: {error}");
                assert!(error.ends_with("The live database was not touched"));
                assert!(job.safety.is_some());
                assert_eq!(node.query(node.engine.show).await, before);
                assert_eq!(node.postgres_databases().await, "app,postgres");
            }
            no_safety_no_restore(&node, &original).await;

            // A database that no longer exists comes back.
            let maintenance = POSTGRES.client.replace("-d app", "-d postgres");
            shell(scope, &node.container, &maintenance, "DROP DATABASE app")
                .await
                .unwrap();
            let job = node.restore(&backup, Some("a/none.gz")).await;
            assert_eq!(job.error, None);
            assert_eq!(job.safety, None);
            assert_eq!(node.query(node.engine.show).await, before);
        })
        .await;
}

async fn sql_round_trip_and_failures(engine: &Engine) {
    TestScope::new()
        .run(async |scope| {
            let node = Node::new(scope, engine).await;
            let original = round_trip(&node).await;
            corrupt_file(&node).await;

            // A dump that ends early leaves the database incomplete, which
            // the job says, and the safety backup repairs it.
            let whole_backup = node.back_up("a/whole.gz").await;
            let before = node.query(engine.show).await;
            let mut broken = node.dump(&whole_backup);
            broken.truncate(broken.len() / 2);
            broken.extend_from_slice(b"\nTHIS IS NOT SQL;\n");
            let broken = node.store("a/broken.gz", &broken);
            let job = node.restore(&broken, Some("a/rescue.gz")).await;
            let safety = job.safety.unwrap();
            let error = job.error.unwrap();
            assert!(
                error.contains("The database `app` is incomplete"),
                "{error}"
            );
            assert!(error.contains(&safety.id.to_string()), "{error}");
            let job = node.restore(&safety.object, None).await;
            assert_eq!(job.error, None);
            assert_eq!(node.query(engine.show).await, before);

            // The database is gone altogether.
            let no_database = engine.client.replace(" app -e", " -e");
            shell(scope, &node.container, &no_database, "DROP DATABASE app")
                .await
                .unwrap();
            let job = node.restore(&whole_backup, Some("a/none.gz")).await;
            assert_eq!(job.error, None);
            assert_eq!(job.safety, None);
            assert_eq!(node.query(engine.show).await, before);

            no_safety_no_restore(&node, &original).await;
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn mysql_round_trip_and_failures() {
    sql_round_trip_and_failures(&MYSQL).await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn mariadb_round_trip_and_failures() {
    sql_round_trip_and_failures(&MARIADB).await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn mongodb_round_trip_and_failures() {
    TestScope::new()
        .run(async |scope| {
            let node = Node::new(scope, &MONGODB).await;
            let original = round_trip(&node).await;
            corrupt_file(&node).await;

            let backup = node.back_up("a/whole.gz").await;
            let mut cut = node.dump(&backup);
            cut.truncate(cut.len() / 2);
            let cut = node.store("a/cut.gz", &cut);
            let job = node.restore(&cut, Some("a/rescue.gz")).await;
            let error = job.error.unwrap();
            assert!(error.contains("Some collections may be replaced"), "{error}");
            let job = node.restore(&job.safety.unwrap().object, None).await;
            assert_eq!(job.error, None);

            // Every database at once, without the server's own.
            node.query("db.getSiblingDB('second').things.insertOne({_id: 'kept'})")
                .await;
            let mut access = node.access();
            access.database = None;
            let id = BackupId::generate();
            node.runner
                .back_up(
                    node.def.clone(),
                    RunBackup {
                        id,
                        access: access.clone(),
                        key: BackupKey::new("a/all.gz").unwrap(),
                        target: node.target.clone(),
                        previous_size: None,
                    },
                )
                .await
                .unwrap();
            let all = node.finished(id).await.object.unwrap();
            node.query("db.getSiblingDB('second').things.drop(); db.notes.drop()")
                .await;
            let id = BackupId::generate();
            node.runner
                .restore(
                    node.def.clone(),
                    RestoreBackup {
                        id,
                        access,
                        object: all,
                        source: node.target.clone(),
                        safety: None,
                    },
                )
                .await
                .unwrap();
            assert_eq!(node.finished(id).await.error, None);
            let count = "db.getSiblingDB('second').things.countDocuments() + ' ' + (db.notes.countDocuments() > 0)";
            assert_eq!(node.query(count).await, "1 true");

            // A name nobody uses gives no backup.
            let id = BackupId::generate();
            let mut access = node.access();
            access.database = Some(DatabaseIdent::new("mistyped").unwrap());
            node.runner
                .back_up(
                    node.def.clone(),
                    RunBackup {
                        id,
                        access,
                        key: BackupKey::new("a/none.gz").unwrap(),
                        target: node.target.clone(),
                        previous_size: None,
                    },
                )
                .await
                .unwrap();
            let error = node.finished(id).await.error.unwrap();
            assert!(error.contains("`mistyped` does not exist"), "{error}");

            no_safety_no_restore(&node, &original).await;
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn an_s3_server_keeps_and_returns_a_backup() {
    TestScope::new()
        .run(async |scope| {
            let (user, password) = ("zefir-test", "zefir-test-secret");
            let minio = start(
                scope,
                "s3",
                MINIO,
                env(&[
                    ("MINIO_ROOT_USER", user),
                    ("MINIO_ROOT_PASSWORD", password),
                ]),
                &["/data"],
                Some(vec!["server".into(), "/data".into()]),
                vec![PublishedPort {
                    host_ip: [127, 0, 0, 1].into(),
                    host_port: 0,
                    container_port: NonZeroU16::new(9000).unwrap(),
                    protocol: PortProtocol::Tcp,
                }],
            )
            .await;
            let make_bucket = "mc alias set t http://127.0.0.1:9000 \"$MINIO_ROOT_USER\" \"$MINIO_ROOT_PASSWORD\" >/dev/null && mc mb --ignore-existing t/backups";
            eventually(scope, &minio, make_bucket, "").await;
            let ports = scope
                .docker
                .inspect_container(&minio, None::<InspectContainerOptions>)
                .await
                .unwrap()
                .network_settings
                .unwrap()
                .ports
                .unwrap();
            let port = ports["9000/tcp"].as_ref().unwrap()[0]
                .host_port
                .clone()
                .unwrap();
            let access = S3Access {
                id: BackupDestinationId::generate(),
                location: S3Location {
                    endpoint: "https://s3.example.com".into(),
                    region: "us-east-1".into(),
                    bucket: "backups".into(),
                    prefix: None,
                    access_key_id: user.into(),
                    addressing: S3Addressing::Path,
                },
                secret_key: SecretValue::new(password),
            };
            let node = Node::with_s3(
                scope,
                &POSTGRES,
                Some((format!("http://127.0.0.1:{port}"), access)),
            )
            .await;
            round_trip(&node).await;

            let list = "mc find t/backups; mc ls --incomplete --recursive t/backups";
            let listed = shell(scope, &minio, list, "").await.unwrap();
            assert_eq!(listed, "t/backups/a/first.gz\nt/backups/a/safety.gz");

            // More than one part: random data does not compress.
            node.query("CREATE TABLE big AS SELECT string_agg(gen_random_uuid()::text || md5(random()::text) || random()::text, '') AS body FROM generate_series(1, 700000) GROUP BY generate_series % 100")
                .await;
            let sum = "SELECT md5(string_agg(md5(body), ',' ORDER BY md5(body))) FROM big";
            let before = node.query(sum).await;
            let backup = node.back_up("a/big.gz").await;
            assert!(backup.size > 32 * 1024 * 1024, "{}", backup.size);
            node.query("TRUNCATE big").await;
            assert_eq!(node.restore(&backup, None).await.error, None);
            assert_eq!(node.query(sum).await, before);

            // Someone replaced the object.
            shell(scope, &minio, "echo other | mc pipe t/backups/a/big.gz", "")
                .await
                .unwrap();
            let job = node.restore(&backup, None).await;
            assert_eq!(job.status, JobStatus::Failed);
            assert_eq!(node.query(sum).await, before);
            assert!(!node.dir.path().join(".restore").read_dir().is_ok_and(|mut d| d.next().is_some()));

            node.runner
                .delete(zefir_domain::backup::DeleteBackup {
                    key: backup.key.clone(),
                    target: node.target.clone(),
                })
                .await
                .unwrap();
            let listed = shell(scope, &minio, list, "").await.unwrap();
            assert_eq!(listed, "t/backups/a/first.gz\nt/backups/a/safety.gz");
        })
        .await;
}
