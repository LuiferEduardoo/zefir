//! The executor, the rollback and finalize against fakes: no Docker, no nginx,
//! no Control Plane. Every fake appends what it does to one shared log.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

use std::collections::{BTreeMap, BTreeSet};
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use zefir_adapters::discovery::nginx::parse;
use zefir_domain::migration::{
    DiscoveredEnv, DiscoveredMount, MigrationSelection, MountSource, NginxHost, Planner,
};
use zefir_domain::ports::{
    ManualClock, MigrationError, MigrationEvent, MigrationExecutor, MigrationProgress,
};
use zefir_domain::{
    Hostname, ProjectName, RegistryAuth, RegistryHost, SecretValue, ServiceName, Timestamp,
};

use super::executor::{Executor, Ports, import_spec};
use super::manifest::{MANIFEST, Manifest, ServiceState};
use super::ports::{
    Backups, ContainerState, Containers, ControlPlane, Edge, ImportSpec, NginxControl,
    NginxLocator, Rebind, StepError,
};
use super::registries::DockerLogins;
use super::rollback;
use crate::install::facts::tests::container;

const SHOP: &str = "/etc/nginx/sites-enabled/shop";
const BLOG: &str = "/etc/nginx/sites-enabled/blog";
const MAIN: &str = "/etc/nginx/nginx.conf";
/// A site no container serves: it stays in nginx whatever is migrated.
const WIKI: &str = "/etc/nginx/sites-enabled/wiki";

const MAIN_TEXT: &str = "http {\n    include /etc/nginx/sites-enabled/*;\n}\n";
const SHOP_TEXT: &str = "server {\n    listen 80;\n    server_name shop.example.com;\n    return 301 https://$host$request_uri;\n}\n\nserver {\n    listen 443 ssl;\n    server_name shop.example.com;\n    location / {\n        proxy_pass http://127.0.0.1:3000;\n    }\n}\n";
const BLOG_TEXT: &str = "server {\n    listen 443 ssl;\n    server_name blog.example.com;\n    location / {\n        proxy_pass http://127.0.0.1:2368;\n    }\n}\n";
const WIKI_TEXT: &str = "server {\n    listen 80;\n    server_name wiki.example.com;\n    location / {\n        proxy_pass http://127.0.0.1:4000;\n    }\n}\n";

/// The secret of the shop's environment; must never leak.
const SECRET: &str = "postgres://shop:s3cr3t-pw@db/shop";

type Log = Arc<Mutex<Vec<String>>>;

fn push(log: &Log, op: impl Into<String>) {
    log.lock().unwrap().push(op.into());
}

fn fail(failures: &Mutex<BTreeSet<String>>, op: &str) -> Result<(), StepError> {
    if failures.lock().unwrap().contains(op) {
        Err(StepError::new(format!("{op} failed (injected)")))
    } else {
        Ok(())
    }
}

/// Shared by every fake: the log, injected failures and the routed domains.
#[derive(Default)]
struct World {
    log: Log,
    failures: Mutex<BTreeSet<String>>,
    routed: Mutex<BTreeSet<String>>,
    containers: Mutex<BTreeMap<String, (bool, String)>>,
    files: Mutex<BTreeMap<String, String>>,
    nginx_tests: Mutex<usize>,
    nginx_reloads: Mutex<usize>,
    publishes_web_ports: Mutex<bool>,
    /// Caddy runs (its container exists and is started).
    edge_running: Mutex<bool>,
    backups: Mutex<BTreeMap<PathBuf, Vec<u8>>>,
    services: Mutex<BTreeSet<String>>,
    /// Registry credentials in Zefir, by host.
    registries: Mutex<BTreeMap<RegistryHost, RegistryAuth>>,
    /// The host's `docker login` credentials.
    logins: Mutex<Vec<RegistryAuth>>,
}

impl World {
    fn fail(&self, op: &str) {
        self.failures.lock().unwrap().insert(op.to_owned());
    }

    fn ops(&self) -> Vec<String> {
        self.log.lock().unwrap().clone()
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut *self.log.lock().unwrap())
    }

    fn file(&self, path: &str) -> String {
        self.files.lock().unwrap()[path].clone()
    }

    fn running(&self, name: &str) -> bool {
        self.containers.lock().unwrap()[name].0
    }

    fn policy(&self, name: &str) -> String {
        self.containers.lock().unwrap()[name].1.clone()
    }
}

struct FakeContainers(Arc<World>);

#[async_trait]
impl Containers for FakeContainers {
    async fn inspect(&self, name: &str) -> Result<Option<ContainerState>, StepError> {
        Ok(self
            .0
            .containers
            .lock()
            .unwrap()
            .get(name)
            .map(|(running, policy)| ContainerState {
                running: *running,
                restart_policy: policy.clone(),
                published_ports: Vec::new(),
                inspect: format!("{{\"Name\": \"/{name}\"}}"),
            }))
    }

    async fn stop(&self, name: &str) -> Result<(), StepError> {
        fail(&self.0.failures, &format!("stop {name}"))?;
        push(&self.0.log, format!("stop {name}"));
        self.0.containers.lock().unwrap().get_mut(name).unwrap().0 = false;
        Ok(())
    }

    async fn start(&self, name: &str) -> Result<(), StepError> {
        fail(&self.0.failures, &format!("start {name}"))?;
        push(&self.0.log, format!("start {name}"));
        self.0.containers.lock().unwrap().get_mut(name).unwrap().0 = true;
        Ok(())
    }

    async fn remove(&self, name: &str) -> Result<(), StepError> {
        push(&self.0.log, format!("remove {name}"));
        let mut containers = self.0.containers.lock().unwrap();
        if containers.get(name).is_some_and(|c| c.0) {
            return Err(StepError::new("running"));
        }
        containers.remove(name);
        Ok(())
    }

    async fn set_restart_policy(&self, name: &str, policy: &str) -> Result<(), StepError> {
        push(&self.0.log, format!("policy {name} {policy}"));
        self.0.containers.lock().unwrap().get_mut(name).unwrap().1 = policy.to_owned();
        Ok(())
    }
}

struct FakeNginx(Arc<World>);

#[async_trait]
impl NginxControl for FakeNginx {
    async fn dump(&self) -> Result<String, StepError> {
        Ok(dump(&self.0.files.lock().unwrap()))
    }

    async fn read(&self, path: &str) -> Result<String, StepError> {
        Ok(self.0.file(path))
    }

    async fn write(&self, path: &str, contents: &str) -> Result<(), StepError> {
        fail(&self.0.failures, "nginx write")?;
        push(&self.0.log, format!("write {path}"));
        self.0
            .files
            .lock()
            .unwrap()
            .insert(path.to_owned(), contents.to_owned());
        Ok(())
    }

    async fn test(&self) -> Result<(), StepError> {
        let count = {
            let mut tests = self.0.nginx_tests.lock().unwrap();
            *tests += 1;
            *tests
        };
        fail(&self.0.failures, &format!("nginx -t #{count}"))?;
        fail(&self.0.failures, "nginx -t")?;
        // The written configuration must still parse.
        parse(&dump(&self.0.files.lock().unwrap())).map_err(|e| StepError::new(e.to_string()))?;
        push(&self.0.log, "nginx -t");
        Ok(())
    }

    async fn reload(&self) -> Result<(), StepError> {
        let count = {
            let mut reloads = self.0.nginx_reloads.lock().unwrap();
            *reloads += 1;
            *reloads
        };
        fail(&self.0.failures, &format!("nginx reload #{count}"))?;
        push(&self.0.log, "nginx reload");
        Ok(())
    }

    async fn stop(&self) -> Result<Option<String>, StepError> {
        push(&self.0.log, "nginx stop");
        Ok(Some("unless-stopped".to_owned()))
    }

    async fn start(&self, restore: Option<&str>) -> Result<(), StepError> {
        push(
            &self.0.log,
            format!("nginx start {}", restore.unwrap_or("-")),
        );
        Ok(())
    }

    async fn publishes_web_ports(&self) -> Result<bool, StepError> {
        Ok(*self.0.publishes_web_ports.lock().unwrap())
    }

    async fn prepare_rebind(&self, port: u16) -> Result<Rebind, StepError> {
        push(&self.0.log, format!("nginx prepare {port}"));
        Ok(Rebind {
            listen: format!("172.18.0.1:{port}"),
            dial: format!("172.18.0.1:{port}"),
            joined: false,
        })
    }

    async fn undo_rebind(&self, _rebind: &Rebind) -> Result<(), StepError> {
        push(&self.0.log, "nginx undo prepare");
        Ok(())
    }
}

struct Locator(Arc<World>);

impl NginxLocator for Locator {
    fn locate(&self, _host: &NginxHost) -> Box<dyn NginxControl> {
        Box::new(FakeNginx(Arc::clone(&self.0)))
    }
}

struct FakeEdge(Arc<World>);

#[async_trait]
impl Edge for FakeEdge {
    async fn start(&self) -> Result<bool, StepError> {
        fail(&self.0.failures, "edge start")?;
        push(&self.0.log, "edge start");
        let was_running = std::mem::replace(&mut *self.0.edge_running.lock().unwrap(), true);
        Ok(!was_running)
    }

    async fn stop(&self) -> Result<(), StepError> {
        push(&self.0.log, "edge stop");
        *self.0.edge_running.lock().unwrap() = false;
        Ok(())
    }

    async fn set_fallback(&self, hosts: &[Hostname], dial: &str) -> Result<(), StepError> {
        let hosts: Vec<&str> = hosts.iter().map(Hostname::as_str).collect();
        push(
            &self.0.log,
            format!("fallback [{}] -> {dial}", hosts.join(" ")),
        );
        Ok(())
    }

    async fn remove_fallback(&self) -> Result<(), StepError> {
        push(&self.0.log, "fallback removed");
        Ok(())
    }

    async fn serves(&self, host: &Hostname) -> Result<bool, StepError> {
        fail(&self.0.failures, &format!("serves {host}"))?;
        Ok(self.0.routed.lock().unwrap().contains(host.as_str()))
    }
}

struct FakeApi(Arc<World>);

#[async_trait]
impl ControlPlane for FakeApi {
    async fn check(&self) -> Result<(), StepError> {
        fail(&self.0.failures, "api check")
    }

    async fn connect(&self) -> Result<(), StepError> {
        fail(&self.0.failures, "api connect")?;
        push(&self.0.log, "api connect");
        Ok(())
    }

    async fn ensure_project(&self, project: &ProjectName) -> Result<(), StepError> {
        push(&self.0.log, format!("project {project}"));
        Ok(())
    }

    async fn create_service(&self, spec: &ImportSpec) -> Result<(), StepError> {
        fail(&self.0.failures, &format!("create {}", spec.name()))?;
        let env: Vec<String> = spec.env.iter().map(|(k, _)| k.to_string()).collect();
        let secrets: Vec<String> = spec.secrets.iter().map(|(k, _)| k.to_string()).collect();
        push(
            &self.0.log,
            format!(
                "create {} env=[{}] secrets=[{}]{}",
                spec.name(),
                env.join(" "),
                secrets.join(" "),
                if spec.stop_first { " stop-first" } else { "" }
            ),
        );
        self.0.services.lock().unwrap().insert(spec.name());
        Ok(())
    }

    async fn set_secrets(&self, spec: &ImportSpec) -> Result<(), StepError> {
        fail(&self.0.failures, &format!("secrets {}", spec.name()))?;
        push(&self.0.log, format!("secrets {}", spec.name()));
        Ok(())
    }

    async fn deploy(&self, spec: &ImportSpec) -> Result<(), StepError> {
        fail(&self.0.failures, &format!("deploy {}", spec.name()))?;
        push(&self.0.log, format!("deploy {}", spec.name()));
        Ok(())
    }

    async fn route_domains(&self, spec: &ImportSpec) -> Result<(), StepError> {
        fail(&self.0.failures, &format!("domains {}", spec.name()))?;
        let domains: Vec<String> = spec.domains.iter().map(ToString::to_string).collect();
        push(
            &self.0.log,
            format!("domains {} [{}]", spec.name(), domains.join(" ")),
        );
        self.0.routed.lock().unwrap().extend(domains);
        Ok(())
    }

    async fn runs(&self, project: &ProjectName, service: &ServiceName) -> Result<bool, StepError> {
        let name = format!("{project}/{service}");
        Ok(fail(&self.0.failures, &format!("runs {name}")).is_ok())
    }

    async fn registry_hosts(&self) -> Result<Vec<RegistryHost>, StepError> {
        fail(&self.0.failures, "api registries")?;
        push(&self.0.log, "api registries");
        Ok(self.0.registries.lock().unwrap().keys().cloned().collect())
    }

    async fn add_registry(&self, auth: &RegistryAuth) -> Result<(), StepError> {
        fail(&self.0.failures, &format!("registry {}", auth.host))?;
        push(&self.0.log, format!("registry {}", auth.host));
        self.0
            .registries
            .lock()
            .unwrap()
            .insert(auth.host.clone(), auth.clone());
        Ok(())
    }

    async fn delete_service(
        &self,
        project: &ProjectName,
        service: &ServiceName,
    ) -> Result<(), StepError> {
        let name = format!("{project}/{service}");
        push(&self.0.log, format!("delete {name}"));
        self.0.services.lock().unwrap().remove(&name);
        Ok(())
    }
}

struct FakeLogins(Arc<World>);

impl DockerLogins for FakeLogins {
    fn source(&self) -> String {
        "/root/.docker/config.json".to_owned()
    }

    fn load(&self) -> Result<Vec<RegistryAuth>, StepError> {
        fail(&self.0.failures, "logins")?;
        Ok(self.0.logins.lock().unwrap().clone())
    }
}

struct FakeBackups(Arc<World>);

impl Backups for FakeBackups {
    fn create(&self, name: &str) -> Result<PathBuf, StepError> {
        Ok(Path::new("/var/lib/zefir/migration").join(name))
    }

    fn write(&self, dir: &Path, file: &str, contents: &[u8]) -> Result<(), StepError> {
        self.0
            .backups
            .lock()
            .unwrap()
            .insert(dir.join(file), contents.to_vec());
        Ok(())
    }

    fn read(&self, dir: &Path, file: &str) -> Result<Vec<u8>, StepError> {
        self.0
            .backups
            .lock()
            .unwrap()
            .get(&dir.join(file))
            .cloned()
            .ok_or_else(|| StepError::new(format!("no {file}")))
    }

    fn latest(&self) -> Result<Option<PathBuf>, StepError> {
        Ok(None)
    }

    fn check(&self) -> Result<(), StepError> {
        fail(&self.0.failures, "backups check")
    }
}

#[derive(Default)]
struct Lines(Mutex<Vec<String>>);

impl MigrationProgress for Lines {
    fn report(&self, event: MigrationEvent) {
        self.0.lock().unwrap().push(event.to_string());
    }
}

impl Lines {
    fn all(&self) -> Vec<String> {
        self.0.lock().unwrap().clone()
    }
}

fn dump(files: &BTreeMap<String, String>) -> String {
    let mut out =
        String::from("nginx: configuration file /etc/nginx/nginx.conf test is successful\n");
    for path in [MAIN, SHOP, BLOG, WIKI] {
        if let Some(text) = files.get(path) {
            out.push_str("# configuration file ");
            out.push_str(path);
            out.push_str(":\n");
            out.push_str(text);
        }
    }
    out
}

fn world() -> Arc<World> {
    let world = Arc::new(World::default());
    {
        let mut files = world.files.lock().unwrap();
        files.insert(MAIN.into(), MAIN_TEXT.into());
        files.insert(SHOP.into(), SHOP_TEXT.into());
        files.insert(BLOG.into(), BLOG_TEXT.into());
    }
    {
        let mut containers = world.containers.lock().unwrap();
        for name in ["shop", "blog", "db", "other"] {
            containers.insert(name.into(), (true, "unless-stopped".into()));
        }
    }
    world
}

fn ports(world: &Arc<World>) -> Ports {
    ports_at(world, 1_798_000_000_000)
}

/// The ports of a migration started at `millis` (its backup is named after
/// it).
fn ports_at(world: &Arc<World>, millis: i64) -> Ports {
    Ports {
        containers: Arc::new(FakeContainers(Arc::clone(world))),
        nginx: Arc::new(Locator(Arc::clone(world))),
        edge: Arc::new(FakeEdge(Arc::clone(world))),
        api: Arc::new(FakeApi(Arc::clone(world))),
        backups: Arc::new(FakeBackups(Arc::clone(world))),
        clock: Arc::new(ManualClock::new(Timestamp::from_millis(millis))),
        logins: Arc::new(FakeLogins(Arc::clone(world))),
    }
}

/// Candidates in order: shop (0), blog (1), db (2), other (3).
fn selection(world: &World, selected: &[usize], nginx: Option<NginxHost>) -> MigrationSelection {
    let mut shop = container("shop", "acme/shop:1", &[3000]);
    shop.env =
        DiscoveredEnv::from_docker([format!("DATABASE_URL={SECRET}").as_str(), "RUST_LOG=info"]);
    let blog = container("blog", "ghost:5", &[2368]);
    let mut db = container("db", "postgres:17", &[]);
    db.mounts = vec![DiscoveredMount {
        source: MountSource::Volume("pgdata".into()),
        target: "/var/lib/postgresql/data".into(),
        read_only: false,
    }];
    let other = container("other", "acme/other:1", &[]);
    let config = parse(&dump(&world.files.lock().unwrap())).unwrap();
    let plan = Planner::new().plan(&[shop, blog, db, other], Some(&config));
    MigrationSelection::new(
        plan,
        selected.iter().copied(),
        nginx,
        NonZeroU16::new(8080).unwrap(),
    )
    .unwrap()
}

fn position(ops: &[String], op: &str) -> usize {
    ops.iter()
        .position(|o| o.starts_with(op))
        .unwrap_or_else(|| panic!("no `{op}` in {ops:#?}"))
}

fn manifest(world: &World) -> Manifest {
    let bytes = world
        .backups
        .lock()
        .unwrap()
        .iter()
        .find(|(path, _)| path.ends_with(MANIFEST))
        .map(|(_, bytes)| bytes.clone())
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

fn backup_dir() -> PathBuf {
    PathBuf::from("/var/lib/zefir/migration/20261223T042640Z")
}

/// A second migration, one minute after the first.
const LATER: i64 = 1_798_000_060_000;

fn later_backup_dir() -> PathBuf {
    PathBuf::from("/var/lib/zefir/migration/20261223T042740Z")
}

async fn migrate(
    world: &Arc<World>,
    selected: &[usize],
) -> (
    Result<zefir_domain::ports::MigrationOutcome, MigrationError>,
    Lines,
) {
    let selection = selection(world, selected, Some(NginxHost::Host));
    let lines = Lines::default();
    let outcome = Executor::new(ports(world))
        .migrate(&selection, &lines)
        .await;
    (outcome, lines)
}

#[test]
fn candidates_become_import_specs() {
    let world = world();
    let selection = selection(&world, &[0, 1, 2], Some(NginxHost::Host));
    let specs: Vec<ImportSpec> = selection.candidates().map(import_spec).collect();
    let names: Vec<String> = specs.iter().map(ImportSpec::name).collect();
    assert_eq!(names, ["imported/shop", "imported/blog", "imported/db"]);
    let shop = &specs[0];
    assert_eq!(shop.image, "acme/shop:1");
    assert_eq!(shop.domains, [Hostname::new("shop.example.com").unwrap()]);
    assert_eq!(shop.exposure.port().map(NonZeroU16::get), Some(80));
    assert_eq!(shop.env.len(), 1);
    assert_eq!(shop.env[0].0.as_str(), "RUST_LOG");
    assert_eq!(shop.secrets.len(), 1);
    assert_eq!(shop.secrets[0].0.as_str(), "DATABASE_URL");
    assert!(!shop.stop_first);
    assert!(
        !format!("{shop:?}").contains("s3cr3t"),
        "Debug hides values"
    );
    let db = &specs[2];
    assert!(db.stop_first);
    assert_eq!(db.domains, Vec::<Hostname>::new());
    assert_eq!(db.volumes.len(), 1);
}

#[tokio::test]
async fn an_empty_selection_changes_nothing() {
    let world = world();
    let selection = selection(&world, &[], Some(NginxHost::Host));
    let executor = Executor::new(ports(&world));
    executor.preflight(&selection).await.unwrap();
    let outcome = executor
        .migrate(&selection, &Lines::default())
        .await
        .unwrap();
    assert_eq!(outcome, zefir_domain::ports::MigrationOutcome::default());
    assert_eq!(world.ops(), Vec::<String>::new());
    assert!(world.backups.lock().unwrap().is_empty());
}

#[tokio::test]
async fn preflight_only_reads() {
    let world = world();
    let selection = selection(&world, &[0, 1, 2], Some(NginxHost::Host));
    Executor::new(ports(&world))
        .preflight(&selection)
        .await
        .unwrap();
    assert_eq!(world.ops(), ["nginx -t"]);
    assert!(world.backups.lock().unwrap().is_empty());

    world.fail("api check");
    let err = Executor::new(ports(&world))
        .preflight(&selection)
        .await
        .unwrap_err();
    assert!(matches!(err, MigrationError::Unavailable(_)), "{err}");
}

#[tokio::test]
async fn migrates_every_selected_service_and_retires_nginx() {
    let world = world();
    let (outcome, lines) = migrate(&world, &[0, 1, 2]).await;
    let outcome = outcome.unwrap();
    assert_eq!(
        outcome.migrated,
        ["imported/shop", "imported/blog", "imported/db"]
    );
    assert_eq!(outcome.rolled_back, Vec::<(String, String)>::new());
    assert_eq!(
        outcome.backup.as_deref(),
        Some(backup_dir().to_str().unwrap())
    );
    let ops = world.ops();

    // The backup comes first: originals, `nginx -T`, `docker inspect`.
    {
        let backups = world.backups.lock().unwrap();
        let dir = backup_dir();
        assert_eq!(
            backups[&dir.join("files/etc/nginx/sites-enabled/shop")],
            SHOP_TEXT.as_bytes()
        );
        assert!(backups.contains_key(&dir.join("nginx-T.txt")));
        assert!(backups.contains_key(&dir.join("containers/shop.json")));
        assert!(!backups.contains_key(&dir.join("containers/other.json")));
    }

    // Hand-over: nginx moves, then Caddy starts and forwards every domain.
    let prepare = position(&ops, "nginx prepare 8080");
    let reload = position(&ops, "nginx reload");
    let edge = position(&ops, "edge start");
    let fallback = position(
        &ops,
        "fallback [blog.example.com shop.example.com] -> 172.18.0.1:8080",
    );
    let connect = position(&ops, "api connect");
    assert!(
        prepare < reload && reload < edge && edge < fallback && fallback < connect,
        "{ops:#?}"
    );

    // Blue-green: deploy and route before stopping the old container.
    let create = position(
        &ops,
        "create imported/shop env=[RUST_LOG] secrets=[DATABASE_URL]",
    );
    let secrets = position(&ops, "secrets imported/shop");
    let deploy = position(&ops, "deploy imported/shop");
    let route = position(&ops, "domains imported/shop [shop.example.com]");
    let policy = position(&ops, "policy shop no");
    let stop = position(&ops, "stop shop");
    let disabled = ops[stop..]
        .iter()
        .position(|o| o == "fallback [blog.example.com] -> 172.18.0.1:8080")
        .unwrap()
        + stop;
    assert!(
        connect < create
            && create < secrets
            && secrets < deploy
            && deploy < route
            && route < policy
            && policy < stop
            && stop < disabled,
        "{ops:#?}"
    );

    // Stop-first: the database stops before its new container starts.
    let db_stop = position(&ops, "stop db");
    let db_deploy = position(&ops, "deploy imported/db");
    assert!(db_stop < db_deploy, "{ops:#?}");
    assert!(
        ops.iter()
            .any(|o| o.starts_with("create imported/db") && o.ends_with("stop-first"))
    );

    // Nothing serves through nginx any more: fallback removed, nginx stopped.
    let removed = position(&ops, "fallback removed");
    let nginx_stop = position(&ops, "nginx stop");
    assert!(removed > db_deploy && nginx_stop > removed, "{ops:#?}");

    // Safety: the unselected container is untouched, nothing is removed.
    assert!(!ops.iter().any(|o| o.contains("other")), "{ops:#?}");
    assert!(!ops.iter().any(|o| o.starts_with("remove ")), "{ops:#?}");
    for name in ["shop", "blog", "db"] {
        assert!(!world.running(name));
        assert_eq!(world.policy(name), "no");
    }
    assert!(world.running("other"));

    // nginx's files: every site commented out, nothing deleted.
    let shop_file = world.file(SHOP);
    assert!(
        shop_file
            .lines()
            .all(|l| l.is_empty() || l.starts_with("# zefir-migrate: ")),
        "{shop_file}"
    );
    assert_eq!(world.file(MAIN), MAIN_TEXT);

    // The record says what to undo.
    let manifest = manifest(&world);
    assert!(manifest.edge_started);
    let nginx = manifest.nginx.as_ref().unwrap();
    assert!(nginx.prepared && nginx.rewritten && nginx.stopped && !nginx.fallback);
    assert!(
        manifest
            .services
            .iter()
            .all(|s| s.state == ServiceState::Migrated && s.created && s.stopped)
    );
    assert_eq!(
        manifest.services[0].restart_policy.as_deref(),
        Some("unless-stopped")
    );

    // Secrets never appear in the progress.
    assert!(
        !lines.all().iter().any(|l| l.contains("s3cr3t")),
        "{:?}",
        lines.all()
    );
}

#[tokio::test]
async fn kept_sites_stay_in_nginx_behind_caddy() {
    let world = world();
    let (outcome, _) = migrate(&world, &[0]).await;
    assert_eq!(outcome.unwrap().migrated, ["imported/shop"]);
    let ops = world.ops();
    assert!(!ops.iter().any(|o| o == "nginx stop"), "{ops:#?}");
    assert_eq!(
        ops.last().unwrap(),
        "fallback [blog.example.com] -> 172.18.0.1:8080"
    );
    let config = parse(&dump(&world.files.lock().unwrap())).unwrap();
    assert_eq!(config.sites.len(), 1);
    let blog = &config.sites[0];
    assert_eq!(blog.server_names, ["blog.example.com"]);
    assert_eq!(blog.listens[0].address.as_deref(), Some("172.18.0.1"));
    assert_eq!(blog.listens[0].port, Some(8080));
    assert!(!blog.listens[0].ssl);
    assert!(world.running("blog"));
    let manifest = manifest(&world);
    assert!(manifest.nginx.as_ref().unwrap().fallback);
}

fn manifest_in(world: &World, dir: &Path) -> Manifest {
    let bytes = world.backups.lock().unwrap()[&dir.join(MANIFEST)].clone();
    serde_json::from_slice(&bytes).unwrap()
}

/// A second `zefir install --migrate` on a host the first one handed over
/// (the production bug of 0.2.0): planned from the configuration the first
/// one left, it must not take ports 80/443 again, must keep the domains nginx
/// still serves in Caddy's fallback route, must leave nginx running, and its
/// rollback must restore the state the first migration left.
#[tokio::test]
async fn a_later_migration_keeps_the_sites_nginx_still_serves() {
    let world = world();
    world
        .files
        .lock()
        .unwrap()
        .insert(WIKI.into(), WIKI_TEXT.into());

    // First migration: the shop; blog and wiki stay in nginx, rebound.
    migrate(&world, &[0]).await.0.unwrap();
    assert_eq!(
        world.ops().last().unwrap(),
        "fallback [blog.example.com wiki.example.com] -> 172.18.0.1:8080"
    );
    let after_first = world.files.lock().unwrap().clone();
    world.take();

    // Second migration: the blog, planned from the rebound configuration.
    let selection = selection(&world, &[1], Some(NginxHost::Host));
    assert_eq!(
        selection
            .handed_over_listen()
            .map(zefir_domain::migration::NginxListen::endpoint)
            .as_deref(),
        Some("172.18.0.1:8080")
    );
    let blog = &selection.plan().candidates[1];
    assert_eq!(blog.domains, [Hostname::new("blog.example.com").unwrap()]);
    assert!(
        !blog
            .findings
            .iter()
            .any(|f| f.to_string().contains("listens on port")),
        "{:?}",
        blog.findings
    );
    let lines = Lines::default();
    let outcome = Executor::new(ports_at(&world, LATER))
        .migrate(&selection, &lines)
        .await
        .unwrap();
    assert_eq!(outcome.migrated, ["imported/blog"]);
    let ops = world.ops();

    // No new hand-over: same address, Caddy keeps running, nothing to undo.
    assert!(
        lines
            .all()
            .iter()
            .any(|l| l.contains("nothing to hand over")),
        "{:?}",
        lines.all()
    );
    for op in [
        "nginx stop",
        "fallback removed",
        "edge stop",
        "nginx undo prepare",
    ] {
        assert!(!ops.iter().any(|o| o == op), "{op}: {ops:#?}");
    }
    // The fallback keeps every domain nginx serves until the blog moved,
    // then the ones it still serves.
    let before = position(
        &ops,
        "fallback [blog.example.com wiki.example.com] -> 172.18.0.1:8080",
    );
    let stop = position(&ops, "stop blog");
    assert!(before < stop, "{ops:#?}");
    assert_eq!(
        ops.last().unwrap(),
        "fallback [wiki.example.com] -> 172.18.0.1:8080"
    );

    // nginx's files: the blog is commented out, the rest is as the first
    // migration left it.
    let config = parse(&dump(&world.files.lock().unwrap())).unwrap();
    assert_eq!(config.sites.len(), 1);
    assert_eq!(config.sites[0].server_names, ["wiki.example.com"]);
    assert!(config.sites[0].handed_over_listen().is_some());
    assert_eq!(world.file(SHOP), after_first[SHOP]);
    assert_eq!(world.file(WIKI), after_first[WIKI]);
    assert!(
        world
            .file(BLOG)
            .lines()
            .all(|l| l.is_empty() || l.starts_with("# zefir-migrate: ")),
        "{}",
        world.file(BLOG)
    );

    let mut manifest = manifest_in(&world, &later_backup_dir());
    assert!(!manifest.edge_started);
    let nginx = manifest.nginx.as_ref().unwrap();
    assert!(nginx.handed_over_before && !nginx.prepared && !nginx.stopped);
    assert!(nginx.fallback && nginx.rewritten);
    assert_eq!(
        nginx.previous_fallback,
        ["blog.example.com", "wiki.example.com"]
    );
    assert_eq!(
        rollback::describe(&manifest),
        [
            "delete the Zefir service imported/blog (its volumes stay)",
            "start container `blog` again",
            "route blog.example.com, wiki.example.com to nginx again, as before this migration",
            "restore 2 nginx files from the backup",
            "reload nginx",
        ]
    );

    // Its rollback restores the state the first migration left.
    world.take();
    let problems = rollback::undo(
        &ports_at(&world, LATER),
        &later_backup_dir(),
        &mut manifest,
        &lines,
    )
    .await;
    assert_eq!(problems, Vec::<String>::new());
    let ops = world.ops();
    assert_eq!(*world.files.lock().unwrap(), after_first);
    assert!(
        ops.iter()
            .any(|o| o == "fallback [blog.example.com wiki.example.com] -> 172.18.0.1:8080"),
        "{ops:#?}"
    );
    for op in [
        "fallback removed",
        "edge stop",
        "nginx undo prepare",
        "nginx start unless-stopped",
    ] {
        assert!(!ops.iter().any(|o| o == op), "{op}: {ops:#?}");
    }
    assert!(ops.iter().any(|o| o == "nginx reload"), "{ops:#?}");
    assert!(world.running("blog"));
    assert!(!world.running("shop"), "the first migration stays");
}

/// A later migration taking nginx's last kept site retires nginx, and its
/// rollback brings nginx and the earlier fallback route back.
#[tokio::test]
async fn a_later_migration_of_the_last_kept_site_retires_nginx() {
    let world = world();
    migrate(&world, &[0]).await.0.unwrap();
    let after_first = world.files.lock().unwrap().clone();
    world.take();

    let selection = selection(&world, &[1], Some(NginxHost::Host));
    let lines = Lines::default();
    Executor::new(ports_at(&world, LATER))
        .migrate(&selection, &lines)
        .await
        .unwrap();
    let ops = world.ops();
    let removed = position(&ops, "fallback removed");
    let stopped = position(&ops, "nginx stop");
    assert!(position(&ops, "stop blog") < removed && removed < stopped);

    world.take();
    let mut manifest = manifest_in(&world, &later_backup_dir());
    let problems = rollback::undo(
        &ports_at(&world, LATER),
        &later_backup_dir(),
        &mut manifest,
        &lines,
    )
    .await;
    assert_eq!(problems, Vec::<String>::new());
    let ops = world.ops();
    assert!(
        ops.iter()
            .any(|o| o == "fallback [blog.example.com] -> 172.18.0.1:8080"),
        "{ops:#?}"
    );
    assert!(
        ops.iter().any(|o| o == "nginx start unless-stopped"),
        "{ops:#?}"
    );
    assert!(
        !ops.iter()
            .any(|o| o == "edge stop" || o == "nginx undo prepare")
    );
    assert_eq!(*world.files.lock().unwrap(), after_first);
}

/// The steps a failure can hit while migrating the shop, and whether the old
/// container was stopped by then.
const SHOP_FAILURES: &[(&str, bool)] = &[
    ("create imported/shop", false),
    ("secrets imported/shop", false),
    ("deploy imported/shop", false),
    ("domains imported/shop", false),
    ("stop shop", true),
    ("nginx -t #3", true),
    ("runs imported/shop", true),
    ("serves shop.example.com", true),
];

#[tokio::test]
async fn a_failure_at_any_step_restores_that_service_only() {
    for &(step, stopped) in SHOP_FAILURES {
        let world = world();
        world.fail(step);
        let (outcome, lines) = migrate(&world, &[0, 1]).await;
        let outcome = outcome.unwrap_or_else(|e| panic!("{step}: {e}"));
        assert_eq!(outcome.migrated, ["imported/blog"], "{step}");
        assert_eq!(outcome.rolled_back.len(), 1, "{step}");
        assert_eq!(outcome.rolled_back[0].0, "imported/shop");
        let reason = &outcome.rolled_back[0].1;
        assert!(
            reason.contains("injected") || reason.contains("does not run"),
            "{step}: {reason}"
        );
        let ops = world.ops();
        assert_eq!(
            ops.iter().any(|o| o == "delete imported/shop"),
            step != "create imported/shop",
            "{step}: {ops:#?}"
        );
        assert!(
            world.running("shop"),
            "{step}: the old container serves again"
        );
        assert_eq!(world.policy("shop"), "unless-stopped", "{step}");
        assert_eq!(
            ops.iter().any(|o| o == "start shop"),
            stopped,
            "{step}: {ops:#?}"
        );
        assert!(
            !world.services.lock().unwrap().contains("imported/shop"),
            "{step}"
        );
        // The shop's site is served by nginx again, behind Caddy.
        let config = parse(&dump(&world.files.lock().unwrap())).unwrap();
        let names: Vec<&str> = config
            .sites
            .iter()
            .flat_map(|s| s.server_names.iter().map(String::as_str))
            .collect();
        assert_eq!(names, ["shop.example.com"], "{step}");
        assert_eq!(
            ops.last().unwrap(),
            "fallback [shop.example.com] -> 172.18.0.1:8080",
            "{step}"
        );
        let manifest = manifest(&world);
        assert_eq!(manifest.services[0].state, ServiceState::Restored, "{step}");
        assert!(
            !manifest.services[0].created && !manifest.services[0].stopped,
            "{step}"
        );
        assert!(lines.all().iter().any(|l| l.contains("restored")), "{step}");
        assert!(!ops.iter().any(|o| o.starts_with("remove ")), "{step}");
    }
}

#[tokio::test]
async fn a_failed_stop_first_deploy_starts_the_database_again() {
    let world = world();
    world.fail("deploy imported/db");
    let (outcome, _) = migrate(&world, &[2]).await;
    let outcome = outcome.unwrap();
    assert_eq!(outcome.migrated, Vec::<String>::new());
    let ops = world.ops();
    let stop = position(&ops, "stop db");
    let delete = position(&ops, "delete imported/db");
    let start = position(&ops, "start db");
    assert!(
        stop < delete && delete < start,
        "the new container goes before the old one starts: {ops:#?}"
    );
    assert!(world.running("db"));
    assert_eq!(world.policy("db"), "unless-stopped");
}

#[tokio::test]
async fn a_hand_over_failure_restores_nginx() {
    for step in [
        "nginx -t #2",
        "nginx reload #1",
        "edge start",
        "api connect",
    ] {
        let world = world();
        world.fail(step);
        let (outcome, lines) = migrate(&world, &[0, 1]).await;
        let err = outcome.unwrap_err();
        assert!(matches!(err, MigrationError::Failed(_)), "{step}: {err}");
        assert!(
            err.to_string().contains("everything was restored"),
            "{step}: {err}"
        );
        assert_eq!(world.file(SHOP), SHOP_TEXT, "{step}");
        assert_eq!(world.file(BLOG), BLOG_TEXT, "{step}");
        let ops = world.ops();
        assert!(
            ops.iter().any(|o| o == "nginx undo prepare"),
            "{step}: {ops:#?}"
        );
        assert_eq!(
            ops.iter().any(|o| o == "edge stop"),
            step == "api connect",
            "{step}: Caddy is stopped only when the migration started it: {ops:#?}"
        );
        assert!(!ops.iter().any(|o| o.starts_with("create ")), "{step}");
        assert!(world.running("shop") && world.running("blog"), "{step}");
        assert!(
            lines
                .all()
                .iter()
                .any(|l| l.contains("rolling everything back")),
            "{step}"
        );
        assert!(manifest(&world).rolled_back, "{step}");
    }
}

#[tokio::test]
async fn an_nginx_container_publishing_the_web_ports_hands_over_by_stopping() {
    let first = world();
    *first.publishes_web_ports.lock().unwrap() = true;
    let container = Some(NginxHost::Container("edge".into()));
    let executor = Executor::new(ports(&first));

    let partial = selection(&first, &[0], container.clone());
    let err = executor.preflight(&partial).await.unwrap_err();
    assert!(err.to_string().contains("publishes ports 80/443"), "{err}");
    assert!(err.to_string().contains("sites-enabled/blog"), "{err}");

    let all = selection(&first, &[0, 1], container.clone());
    let outcome = executor.migrate(&all, &Lines::default()).await.unwrap();
    assert_eq!(outcome.migrated, ["imported/shop", "imported/blog"]);
    let ops = first.ops();
    let stop = position(&ops, "nginx stop");
    let edge = position(&ops, "edge start");
    assert!(stop < edge, "{ops:#?}");
    assert!(
        !ops.iter()
            .any(|o| o.starts_with("write ") || o.starts_with("fallback")),
        "{ops:#?}"
    );

    // There is no nginx to fall back to: one failure undoes everything.
    let second = world();
    *second.publishes_web_ports.lock().unwrap() = true;
    second.fail("deploy imported/blog");
    let outcome = Executor::new(ports(&second))
        .migrate(&selection(&second, &[0, 1], container), &Lines::default())
        .await;
    let err = outcome.unwrap_err();
    assert!(err.to_string().contains("everything was restored"), "{err}");
    let ops = second.ops();
    assert!(ops.iter().any(|o| o == "delete imported/shop"), "{ops:#?}");
    assert!(
        ops.iter().any(|o| o == "nginx start unless-stopped"),
        "{ops:#?}"
    );
    assert!(second.running("shop") && second.running("blog"));
}

#[tokio::test]
async fn without_nginx_containers_move_without_domains() {
    let world = world();
    let selection = selection(&world, &[2], None);
    let outcome = Executor::new(ports(&world))
        .migrate(&selection, &Lines::default())
        .await
        .unwrap();
    assert_eq!(outcome.migrated, ["imported/db"]);
    let ops = world.ops();
    assert!(
        !ops.iter()
            .any(|o| o.starts_with("nginx") || o.starts_with("write")),
        "{ops:#?}"
    );
    assert!(ops.contains(&"edge start".to_owned()));
}

#[tokio::test]
async fn rollback_undoes_a_finished_migration() {
    let world = world();
    migrate(&world, &[0, 1, 2]).await.0.unwrap();
    world.take();
    let mut manifest = manifest(&world);
    let lines = Lines::default();
    let problems = rollback::undo(&ports(&world), &backup_dir(), &mut manifest, &lines).await;
    assert_eq!(problems, Vec::<String>::new());
    let ops = world.ops();
    let deletes: Vec<&String> = ops.iter().filter(|o| o.starts_with("delete ")).collect();
    assert_eq!(
        deletes,
        [
            "delete imported/db",
            "delete imported/blog",
            "delete imported/shop"
        ]
    );
    let edge = position(&ops, "edge stop");
    let start = position(&ops, "start shop");
    let nginx = position(&ops, "nginx start");
    assert!(
        deletes.len() == 3 && edge < start && start < nginx,
        "{ops:#?}"
    );
    for name in ["shop", "blog", "db"] {
        assert!(world.running(name));
        assert_eq!(world.policy(name), "unless-stopped");
    }
    assert_eq!(world.file(SHOP), SHOP_TEXT);
    assert_eq!(world.file(BLOG), BLOG_TEXT);
    assert!(ops.iter().any(|o| o == "nginx undo prepare"));
    assert!(
        !ops.iter()
            .any(|o| o.contains("other") || o.starts_with("remove ")),
        "{ops:#?}"
    );
    assert!(manifest.rolled_back);
    assert_eq!(
        super::manifest::Manifest::load(&FakeBackups(Arc::clone(&world)), &backup_dir()).unwrap(),
        manifest
    );

    // A second rollback finds nothing left to undo.
    world.take();
    let again = rollback::undo(&ports(&world), &backup_dir(), &mut manifest, &lines).await;
    assert_eq!(again, Vec::<String>::new());
    assert!(
        !world
            .ops()
            .iter()
            .any(|o| o.starts_with("delete") || o.starts_with("start")),
        "{:#?}",
        world.ops()
    );
}

#[tokio::test]
async fn finalize_removes_only_the_stopped_old_containers() {
    let world = world();
    world.fail("deploy imported/blog");
    migrate(&world, &[0, 1]).await.0.unwrap();
    world.take();
    let mut manifest = manifest(&world);
    assert_eq!(rollback::removable(&manifest), ["shop"]);
    let problems = rollback::finalize(
        &ports(&world),
        &backup_dir(),
        &mut manifest,
        &Lines::default(),
    )
    .await;
    assert_eq!(problems, Vec::<String>::new());
    assert_eq!(world.ops(), ["remove shop"]);
    assert!(world.containers.lock().unwrap().contains_key("blog"));
    assert_eq!(manifest.services[0].state, ServiceState::Finalized);
    assert_eq!(rollback::removable(&manifest), Vec::<&str>::new());

    // A rollback after finalize cannot start what is gone, and says so.
    let problems = rollback::undo(
        &ports(&world),
        &backup_dir(),
        &mut manifest,
        &Lines::default(),
    )
    .await;
    assert_eq!(problems.len(), 1, "{problems:?}");
    assert!(problems[0].contains("removed it"), "{problems:?}");
}

#[test]
fn describes_a_rollback() {
    let world = world();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(migrate(&world, &[0])).0.unwrap();
    let lines = rollback::describe(&manifest(&world));
    assert_eq!(
        lines,
        [
            "delete the Zefir service imported/shop (its volumes stay)",
            "stop Caddy (ports 80/443 go back to nginx)",
            "start container `shop` again",
            "restore 2 nginx files from the backup",
            "reload nginx",
        ]
    );
}

// --- Registry credentials from `docker login` ----------------------------------

fn login(host: &str, user: &str, password: &str) -> RegistryAuth {
    RegistryAuth {
        host: RegistryHost::new(host).unwrap(),
        username: user.to_owned(),
        password: SecretValue::new(password),
    }
}

#[tokio::test]
async fn docker_login_credentials_of_the_selected_registries_are_imported_first() {
    let world = world();
    *world.logins.lock().unwrap() = vec![
        // The selected images are on Docker Hub (`acme/shop`, `ghost`).
        login("docker.io", "hubuser", "dckr_pat_canary"),
        // No selected image comes from ghcr.io: not imported.
        login("ghcr.io", "acme-bot", "ghp_canary"),
    ];
    let (outcome, lines) = migrate(&world, &[0, 1]).await;
    let outcome = outcome.unwrap();

    let ops = world.ops();
    assert!(position(&ops, "api connect") < position(&ops, "registry docker.io"));
    assert!(position(&ops, "registry docker.io") < position(&ops, "project "));
    assert!(!ops.iter().any(|op| op.contains("ghcr.io")), "{ops:#?}");
    let imported: Vec<_> = world.registries.lock().unwrap().keys().cloned().collect();
    assert_eq!(imported, [RegistryHost::docker_hub()]);
    assert_eq!(
        world.registries.lock().unwrap()[&RegistryHost::docker_hub()],
        login("docker.io", "hubuser", "dckr_pat_canary")
    );
    assert_eq!(outcome.registries, ["docker.io"]);

    let all = lines.all().join("\n");
    assert!(
        all.contains("registry docker.io: imported the `docker login` credential from /root/.docker/config.json"),
        "{all}"
    );
    for secret in ["dckr_pat_canary", "ghp_canary", "hubuser", "acme-bot"] {
        assert!(!all.contains(secret), "{all}");
    }
}

#[tokio::test]
async fn an_existing_zefir_credential_is_never_replaced() {
    let world = world();
    let mine = login("docker.io", "operator", "mine");
    world
        .registries
        .lock()
        .unwrap()
        .insert(RegistryHost::docker_hub(), mine.clone());
    *world.logins.lock().unwrap() = vec![login("index.docker.io", "hubuser", "theirs")];

    let (outcome, lines) = migrate(&world, &[0]).await;
    let outcome = outcome.unwrap();

    assert_eq!(
        world.registries.lock().unwrap()[&RegistryHost::docker_hub()],
        mine
    );
    assert_eq!(outcome.registries, Vec::<String>::new());
    assert!(
        lines
            .all()
            .iter()
            .any(|l| l.contains("Zefir already has a credential")),
        "{:#?}",
        lines.all()
    );
    assert!(!world.ops().iter().any(|op| op.starts_with("registry ")));
}

#[tokio::test]
async fn without_logins_nothing_is_asked_and_failures_do_not_stop_the_migration() {
    // No `docker login` entry: the Control Plane is not even asked.
    let world = world();
    let (outcome, _) = migrate(&world, &[0]).await;
    assert_eq!(outcome.unwrap().migrated, ["imported/shop"]);
    assert!(!world.ops().iter().any(|op| op == "api registries"));

    // An unreadable configuration or a refused import is reported; the
    // services are migrated anyway.
    for failure in ["logins", "registry docker.io"] {
        let world = self::world();
        *world.logins.lock().unwrap() = vec![login("docker.io", "hubuser", "dckr_pat")];
        world.fail(failure);
        let (outcome, lines) = migrate(&world, &[0]).await;
        let outcome = outcome.unwrap();
        assert_eq!(outcome.migrated, ["imported/shop"], "{failure}");
        assert_eq!(outcome.registries, Vec::<String>::new());
        assert!(
            lines.all().iter().any(|l| l.contains("not imported")),
            "{failure}: {:#?}",
            lines.all()
        );
    }
}
