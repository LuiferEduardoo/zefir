//! `zefir install` without a terminal, end to end with fakes: a fake host
//! probe, recorded host actions and a fake migration executor. Nothing here
//! touches the host.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::net::IpAddr;
use std::num::NonZeroU16;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use zefir_cli::CliError;
use zefir_cli::install::batch;
use zefir_cli::install::exec::{Applied, DryRunActions, HostActions};
use zefir_cli::install::facts::{HostFacts, HostProbe};
use zefir_cli::install::options::{Mode, RawOptions};
use zefir_cli::install::paths;
use zefir_cli::install::ready::ReadyProbe;
use zefir_cli::install::steps::Action;
use zefir_domain::Hostname;
use zefir_domain::migration::{
    DiscoveredContainer, DiscoveredEnv, DiscoveredPort, DiscoveredRestart, MigrationSelection,
    NetworkMode, NginxConfig, NginxHost,
};
use zefir_domain::ports::{
    HostListener, MigrationError, MigrationEvent, MigrationExecutor, MigrationOutcome,
    MigrationProgress, PortProtocol,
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
        addresses: vec![SERVER.parse().unwrap()],
        existing: [paths::AGENT_BIN, paths::CONTROL_BIN]
            .into_iter()
            .map(PathBuf::from)
            .collect(),
        ..HostFacts::default()
    }
}

/// The test host's public address.
const SERVER: &str = "203.0.113.7";
/// A domain with no DNS record.
const UNRESOLVED: &str = "nowhere.example.com";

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

    async fn resolve(&self, domain: &Hostname) -> Result<Vec<IpAddr>, String> {
        if domain.as_str() == UNRESOLVED {
            Err("no such host".into())
        } else {
            Ok(vec![SERVER.parse().unwrap()])
        }
    }
}

/// A Control Plane that is ready at once (or never), on a manual clock.
#[derive(Default)]
struct FakeReady {
    down: bool,
    now: Mutex<Duration>,
}

#[async_trait]
impl ReadyProbe for FakeReady {
    async fn healthy(&self) -> bool {
        !self.down
    }
    async fn setup_required(&self) -> Option<bool> {
        Some(true)
    }
    async fn setup_token(&self, _file: &Path) -> Option<String> {
        Some(SETUP_TOKEN.into())
    }
    async fn certificate(&self, _domain: &Hostname) -> Result<(), String> {
        Ok(())
    }
    fn now(&self) -> Duration {
        *self.now.lock().unwrap()
    }
    async fn sleep(&self, duration: Duration) {
        *self.now.lock().unwrap() += duration;
    }
}

const SETUP_TOKEN: &str = "Jq3-setup-token";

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
            registries: Vec::new(),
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
        Arc::new(FakeReady::default()),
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
    assert!(
        run.out
            .contains("[ ok ] dns           cp.example.com resolves to this server (203.0.113.7)"),
        "{}",
        run.out
    );
    // It waited for the Control Plane, then printed where to go.
    assert!(
        run.out
            .contains("  waiting for zefir-control on http://127.0.0.1:8443/healthz"),
        "{}",
        run.out
    );
    assert!(run.out.contains("Zefir is running."), "{}", run.out);
    assert!(run.out.contains("  Dashboard:    https://cp.example.com/"));
    assert!(run.out.contains(&format!("  Setup token:  {SETUP_TOKEN}")));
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
            PathBuf::from("/etc/systemd/system/zefir-updater.path"),
            PathBuf::from("/etc/systemd/system/zefir-updater.service"),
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
        Arc::new(FakeReady {
            down: true,
            ..FakeReady::default()
        }),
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
    // A dry run waits for nothing (the Control Plane is down here).
    assert!(!out.contains("waiting for"), "{out}");
    assert!(!out.contains("Setup token"), "{out}");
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

/// [`host`] with the host's nginx listening on ports 80 and 443.
fn host_with_nginx_on_the_web_ports() -> HostFacts {
    let mut facts = host();
    facts.listeners = [80, 443]
        .into_iter()
        .map(|port| HostListener {
            address: "0.0.0.0".parse().unwrap(),
            port,
            process: Some("nginx".into()),
        })
        .collect();
    facts
}

#[tokio::test]
async fn nginx_on_the_web_ports_without_a_migration_stops_before_any_change() {
    let run = install(
        all_in_one(),
        true,
        host_with_nginx_on_the_web_ports(),
        Arc::default(),
    )
    .await;
    let error = run.result.unwrap_err().to_string();
    assert_eq!(
        error,
        "Caddy cannot be started, and the Control Plane does not run without it: \
         port 80 is held by nginx on the host; port 443 is held by nginx on the host. \
         Free ports 80 and 443 (stop or reconfigure what holds them) and run `zefir install` \
         again, or migrate nginx's containers with `--migrate all` (or `--migrate \
         <container>,…`; the migration screen of the terminal interface) so nginx hands ports \
         80/443 over to Caddy. Nothing was changed."
    );
    assert!(run.out.contains("[warn] port 80"), "{}", run.out);
    assert!(!run.out.contains("Summary"), "{}", run.out);
    assert_eq!(run.actions, []);

    // A dry run reports it the same way.
    let mut raw = all_in_one();
    raw.dry_run = true;
    let run = install(
        raw,
        false,
        host_with_nginx_on_the_web_ports(),
        Arc::default(),
    )
    .await;
    let error = run.result.unwrap_err().to_string();
    assert!(error.starts_with("Caddy cannot be started"), "{error}");
    assert_eq!(run.actions, []);
}

#[tokio::test]
async fn a_migration_takes_the_web_ports_over_from_nginx() {
    let mut raw = all_in_one();
    raw.migrate = "shop".into();
    let executor = Arc::new(FakeExecutor::default());
    let run = install(
        raw,
        true,
        host_with_nginx_on_the_web_ports(),
        executor.clone(),
    )
    .await;
    run.result.unwrap();
    // The migration starts Caddy once nginx released the ports.
    assert!(
        !run.actions
            .iter()
            .any(|a| a.to_string().contains("--name zefir-caddy")),
    );
    assert!(
        run.out
            .contains("note: Caddy is not started yet: the migration starts it"),
        "{}",
        run.out
    );
    assert_eq!(
        *executor.migrated.lock().unwrap(),
        [vec!["imported/shop".to_owned()]]
    );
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

#[tokio::test]
async fn a_domain_that_does_not_resolve_stops_before_any_change() {
    let mut raw = all_in_one();
    raw.domain = UNRESOLVED.into();
    let run = install(raw.clone(), true, host(), Arc::default()).await;
    assert!(run.result.unwrap_err().to_string().contains("check failed"));
    assert!(
        run.out.contains(
            "[FAIL] dns           nowhere.example.com does not resolve (no such host): create an A record"
        ),
        "{}",
        run.out
    );
    assert_eq!(run.actions, []);

    // --skip-dns-check skips it.
    raw.skip_dns_check = true;
    let run = install(raw, true, host(), Arc::default()).await;
    run.result.unwrap();
    assert!(!run.out.contains("] dns"), "{}", run.out);
    assert!(run.out.contains("--skip-dns-check --yes"), "{}", run.out);
}

#[tokio::test]
async fn all_in_one_needs_a_domain_or_no_domain() {
    let mut raw = all_in_one();
    raw.domain = String::new();
    let run = install(raw.clone(), true, host(), Arc::default()).await;
    let error = run.result.unwrap_err().to_string();
    assert!(error.starts_with("--domain: "), "{error}");
    assert!(error.contains("--no-domain"), "{error}");
    assert_eq!(run.actions, []);

    raw.no_domain = true;
    let run = install(raw, true, host(), Arc::default()).await;
    run.result.unwrap();
    assert!(!run.out.contains("] dns"), "{}", run.out);
    assert!(
        run.out
            .contains("http://127.0.0.1:8443/ on this server only"),
        "{}",
        run.out
    );
    let config = run
        .actions
        .iter()
        .find_map(|a| match a {
            Action::WriteFile { path, contents, .. }
                if path == Path::new(paths::CONTROL_CONFIG) =>
            {
                Some(contents.clone())
            }
            _ => None,
        })
        .unwrap();
    assert!(!config.contains("[dashboard]"), "{config}");
}

#[tokio::test]
async fn a_control_plane_that_never_answers_fails_after_installing() {
    let recorder = Recorder::default();
    let mut out = Vec::new();
    let result = batch::run(
        all_in_one(),
        true,
        &FakeProbe { facts: host() },
        &executors(Arc::default()),
        Arc::new(FakeReady {
            down: true,
            ..FakeReady::default()
        }),
        Box::new(recorder.clone()),
        &mut out,
    )
    .await;
    let error = result.unwrap_err().to_string();
    assert!(
        error.contains("did not answer on http://127.0.0.1:8443/healthz within 90 s"),
        "{error}"
    );
    // The installation itself ran.
    assert_eq!(
        recorder.actions().last().unwrap().to_string(),
        "run systemctl restart zefir-control"
    );
}
