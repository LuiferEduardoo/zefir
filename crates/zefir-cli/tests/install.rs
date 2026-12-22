//! `zefir install` without a terminal, end to end with fakes: a fake host
//! probe, recorded host actions and a fake migration executor. Nothing here
//! touches the host.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use zefir_cli::CliError;
use zefir_cli::install::batch;
use zefir_cli::install::exec::{Applied, DryRunActions, HostActions};
use zefir_cli::install::facts::{HostFacts, HostProbe};
use zefir_cli::install::options::{Mode, RawOptions};
use zefir_cli::install::paths;
use zefir_cli::install::steps::Action;
use zefir_domain::migration::{
    DiscoveredContainer, DiscoveredEnv, DiscoveredPort, DiscoveredRestart, MigrationSelection,
    NetworkMode, NginxConfig, NginxHost,
};
use zefir_domain::ports::{
    MigrationError, MigrationEvent, MigrationExecutor, MigrationOutcome, MigrationProgress,
    PortProtocol,
};

const CA: &str = "3b1f8c0a9d2e4f6071829a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f";
const TOKEN: &str = "zfe_canary_token_never_printed";

const NGINX: &str = "\
# configuration file /etc/nginx/nginx.conf:
http {
    server {
        listen 80;
        server_name shop.example.com;
        location / {
            proxy_pass http://127.0.0.1:8081;
        }
    }
    server {
        listen 80;
        server_name blog.example.com;
        location / {
            proxy_pass http://127.0.0.1:9000;
        }
    }
}
";

fn container(name: &str, image: &str, host_port: Option<u16>) -> DiscoveredContainer {
    DiscoveredContainer {
        id: format!("{name}-0123456789"),
        name: name.to_owned(),
        image: image.to_owned(),
        image_in_registry: Some(true),
        running: true,
        env: DiscoveredEnv::new(),
        ports: host_port
            .map(|port| DiscoveredPort {
                container_port: NonZeroU16::new(8080).unwrap(),
                protocol: PortProtocol::Tcp,
                host_ip: Some("127.0.0.1".parse().unwrap()),
                host_port: Some(port),
            })
            .into_iter()
            .collect(),
        mounts: Vec::new(),
        networks: Vec::new(),
        network_mode: NetworkMode::Bridge,
        privileged: false,
        restart: DiscoveredRestart::UnlessStopped,
        command: None,
        entrypoint: None,
        extra_settings: Vec::new(),
        labels: BTreeMap::new(),
    }
}

/// A root host with systemd, Docker (one app behind the host's nginx) and
/// both binaries.
fn host() -> HostFacts {
    HostFacts {
        arch: "x86_64".into(),
        is_root: true,
        systemd: true,
        docker: Ok(vec![
            container("shop", "acme/shop:1", Some(8081)),
            container("blog", "acme/blog:2", Some(9000)),
        ]),
        host_nginx: true,
        free_disk: Some(50 << 30),
        existing: [paths::AGENT_BIN, paths::CONTROL_BIN]
            .into_iter()
            .map(PathBuf::from)
            .collect(),
        ..HostFacts::default()
    }
}

struct FakeProbe {
    facts: HostFacts,
}

#[async_trait]
impl HostProbe for FakeProbe {
    async fn gather(&self, _data_dir: &Path) -> HostFacts {
        self.facts.clone()
    }

    async fn nginx_config(&self, nginx: &NginxHost) -> Result<NginxConfig, String> {
        assert_eq!(nginx, &NginxHost::Host);
        zefir_adapters::discovery::parse(NGINX).map_err(|e| e.to_string())
    }
}

/// Records every action applied.
#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<Action>>>);

impl HostActions for Recorder {
    fn apply(&mut self, action: &Action) -> Result<Applied, String> {
        self.0.lock().unwrap().push(action.clone());
        Ok(Applied {
            log: Vec::new(),
            node_name: matches!(action, Action::Enroll { .. }).then(|| "edge-1".to_owned()),
        })
    }
}

impl Recorder {
    fn actions(&self) -> Vec<Action> {
        self.0.lock().unwrap().clone()
    }
}

/// Accepts or refuses, and records the selections it migrated.
#[derive(Default)]
struct FakeExecutor {
    refuse: bool,
    migrated: Mutex<Vec<Vec<String>>>,
}

#[async_trait]
impl MigrationExecutor for FakeExecutor {
    async fn preflight(&self, selection: &MigrationSelection) -> Result<(), MigrationError> {
        if self.refuse && !selection.is_empty() {
            Err(MigrationError::Unavailable("not on this host".into()))
        } else {
            Ok(())
        }
    }

    async fn migrate(
        &self,
        selection: &MigrationSelection,
        progress: &dyn MigrationProgress,
    ) -> Result<MigrationOutcome, MigrationError> {
        let names: Vec<String> = selection
            .candidates()
            .map(|c| format!("{}/{}", c.project, c.service))
            .collect();
        for name in &names {
            progress.report(MigrationEvent {
                service: Some(name.clone()),
                message: "deployed".into(),
            });
        }
        self.migrated.lock().unwrap().push(names.clone());
        Ok(MigrationOutcome {
            migrated: names,
            rolled_back: Vec::new(),
            backup: Some("/var/lib/zefir/migration/1".into()),
        })
    }
}

struct Outcome {
    result: Result<(), CliError>,
    out: String,
    actions: Vec<Action>,
}

/// Every configuration gets `executor`.
fn executors(executor: Arc<FakeExecutor>) -> zefir_cli::install::Executors {
    Arc::new(move |_| executor.clone())
}

async fn install(
    raw: RawOptions,
    yes: bool,
    facts: HostFacts,
    executor: Arc<FakeExecutor>,
) -> Outcome {
    let recorder = Recorder::default();
    let mut out = Vec::new();
    let executors = executors(executor);
    let result = batch::run(
        raw,
        yes,
        &FakeProbe { facts },
        &executors,
        Box::new(recorder.clone()),
        &mut out,
    )
    .await;
    Outcome {
        result,
        out: String::from_utf8(out).unwrap(),
        actions: recorder.actions(),
    }
}

fn all_in_one() -> RawOptions {
    RawOptions {
        mode: Some(Mode::AllInOne),
        domain: "cp.example.com".into(),
        acme_email: "ops@example.com".into(),
        ..RawOptions::default()
    }
}

#[tokio::test]
async fn installs_all_in_one_with_yes() {
    let run = install(all_in_one(), true, host(), Arc::default()).await;
    run.result.unwrap();
    assert!(run.out.contains("[ ok ] docker"), "{}", run.out);
    assert!(run.out.contains("Migration candidates"));
    assert!(run.out.contains("migrate: nothing"));
    assert!(run.out.contains(
        "command: zefir install --mode all-in-one --domain cp.example.com --acme-email ops@example.com --migrate none --yes"
    ));
    assert!(run.out.contains("zefir-control is installed and running."));
    // nginx holds nothing here: Caddy is started.
    assert!(
        run.actions
            .iter()
            .any(|a| a.to_string().contains("--name zefir-caddy"))
    );
    let written: Vec<PathBuf> = run
        .actions
        .iter()
        .filter_map(|a| match a {
            Action::WriteFile { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(
        written,
        [
            PathBuf::from("/etc/systemd/system/zefir-control.service"),
            PathBuf::from(paths::TMPFILES),
            PathBuf::from(paths::CONTROL_CONFIG),
        ]
    );
    assert_eq!(
        run.actions.last().unwrap().to_string(),
        "run systemctl restart zefir-control"
    );
}

#[tokio::test]
async fn changes_nothing_without_yes() {
    let run = install(all_in_one(), false, host(), Arc::default()).await;
    let error = run.result.unwrap_err().to_string();
    assert!(error.contains("pass --yes"), "{error}");
    assert!(run.out.contains("Summary (all-in-one)"));
    assert_eq!(run.actions, []);
}

#[tokio::test]
async fn a_dry_run_only_describes() {
    let mut raw = all_in_one();
    raw.dry_run = true;
    raw.migrate = "all".into();
    let mut facts = host();
    facts.is_root = false;
    let executor = Arc::new(FakeExecutor {
        refuse: true,
        ..FakeExecutor::default()
    });
    let mut out = Vec::new();
    batch::run(
        raw,
        false,
        &FakeProbe { facts },
        &executors(executor.clone()),
        Box::new(DryRunActions),
        &mut out,
    )
    .await
    .unwrap();
    let out = String::from_utf8(out).unwrap();
    assert!(out.contains("[warn] privileges"), "{out}");
    assert!(out.contains("warning: the migration cannot run: not on this host"));
    assert!(out.contains("would create the system user `zefir`"));
    assert!(out.contains("would write /etc/zefir/zefir.toml (mode 0640)"));
    assert!(out.contains("would migrate `shop` as imported/shop"));
    assert!(out.contains("Dry run: nothing was changed."));
    assert_eq!(
        *executor.migrated.lock().unwrap(),
        Vec::<Vec<String>>::new()
    );
}

#[tokio::test]
async fn a_failed_check_stops_before_any_change() {
    let mut facts = host();
    facts.docker = Err("connection refused".into());
    let run = install(all_in_one(), true, facts, Arc::default()).await;
    assert!(run.result.unwrap_err().to_string().contains("check failed"));
    assert!(run.out.contains("[FAIL] docker"));
    assert_eq!(run.actions, []);
}

#[tokio::test]
async fn migrates_the_chosen_containers_after_installing() {
    let mut raw = all_in_one();
    raw.migrate = "shop".into();
    raw.nginx_port = "8090".into();
    let executor = Arc::new(FakeExecutor::default());
    let run = install(raw, true, host(), executor.clone()).await;
    run.result.unwrap();
    assert!(run.out.contains("shop [ready]"), "{}", run.out);
    assert!(run.out.contains("domains  shop.example.com"));
    assert!(run.out.contains("migrate: shop"));
    assert!(run.out.contains("--migrate shop --nginx-port 8090 --yes"));
    assert!(run.out.contains("migration: imported/shop: deployed"));
    assert!(
        run.out
            .contains("Migrated: imported/shop. Backup: /var/lib/zefir/migration/1.")
    );
    assert_eq!(
        *executor.migrated.lock().unwrap(),
        [vec!["imported/shop".to_owned()]]
    );
}

#[tokio::test]
async fn a_refused_preflight_changes_nothing() {
    let mut raw = all_in_one();
    raw.migrate = "all".into();
    let executor = Arc::new(FakeExecutor {
        refuse: true,
        ..FakeExecutor::default()
    });
    let run = install(raw, true, host(), executor).await;
    let error = run.result.unwrap_err().to_string();
    assert!(error.contains("not on this host"), "{error}");
    assert_eq!(run.actions, []);

    let mut raw = all_in_one();
    raw.migrate = "nope".into();
    let run = install(raw, true, host(), Arc::default()).await;
    assert!(
        run.result
            .unwrap_err()
            .to_string()
            .contains("no candidate container `nope`")
    );
    assert_eq!(run.actions, []);
}

#[tokio::test]
async fn enrolls_an_agent_without_printing_the_token() {
    let raw = RawOptions {
        mode: Some(Mode::Agent),
        cp: "https://cp.example.com:8444".into(),
        token: TOKEN.into(),
        ca_sha256: CA.into(),
        ..RawOptions::default()
    };
    let run = install(raw, true, host(), Arc::default()).await;
    run.result.unwrap();
    assert!(!run.out.contains(TOKEN), "{}", run.out);
    assert!(
        run.out
            .contains("ZEFIR_ENROLL_TOKEN=<token> zefir install --mode agent")
    );
    assert!(run.out.contains("zefir-agent is installed and running."));
    let enroll = run
        .actions
        .iter()
        .find_map(|a| match a {
            Action::Enroll { token, .. } => Some(token.expose().to_owned()),
            _ => None,
        })
        .unwrap();
    assert_eq!(enroll, TOKEN);
    // The configuration names the enrolled node.
    let config = run
        .actions
        .iter()
        .find_map(|a| match a {
            Action::WriteFile { path, contents, .. } if path == Path::new(paths::AGENT_CONFIG) => {
                Some(contents.clone())
            }
            _ => None,
        })
        .unwrap();
    assert!(config.contains("node_name = \"edge-1\""), "{config}");
}

#[tokio::test]
async fn reports_invalid_or_missing_values_before_discovery() {
    let run = install(RawOptions::default(), true, host(), Arc::default()).await;
    assert!(run.result.unwrap_err().to_string().contains("--mode"));
    let raw = RawOptions {
        mode: Some(Mode::Agent),
        cp: "https://cp.example.com:8444".into(),
        ca_sha256: CA.into(),
        ..RawOptions::default()
    };
    let run = install(raw, true, host(), Arc::default()).await;
    assert!(
        run.result
            .unwrap_err()
            .to_string()
            .contains("ZEFIR_ENROLL_TOKEN")
    );
    assert_eq!(run.actions, []);
}
