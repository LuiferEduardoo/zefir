//! The installation as a list of [`Step`]s, planned from the options and the
//! host facts (pure): the summary shows them, a dry run prints them, and
//! [`super::exec::run_steps`] applies them.
//!
//! The steps mirror `deploy/install.sh` (user, directories, unit, enrollment,
//! configuration, `systemctl`) and add what a node needs to serve traffic:
//! the `zefir-edge` network and the Caddy edge container with its Admin API
//! on a Unix socket under `/run/zefir/caddy` (docs/networking.md).

use std::fmt;
use std::path::{Path, PathBuf};

use zefir_domain::NodeTag;
use zefir_domain::migration::{DiscoveredContainer, MigrationSelection};

use super::facts::{HostFacts, PortOwner, port_owner, web_ports_available};
use super::options::{DEFAULT_DATA_DIR, EnrollToken, InstallOptions, Mode, shell_quote};
use super::paths;

/// One host change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    /// `useradd --system` the service user, with `home` as home directory.
    CreateUser {
        /// The user (and its group).
        name: String,
        /// Its home directory (not created).
        home: PathBuf,
    },
    /// Create a directory (and its parents) with `mode`, owned by `owner`
    /// (user and group of the same name), or by root with `group`, or by
    /// root. An existing directory gets the mode and owner too.
    CreateDir {
        /// The directory.
        path: PathBuf,
        /// Its permission bits.
        mode: u32,
        /// Its owner, or root.
        owner: Option<String>,
        /// Its group when the owner is root, or root.
        group: Option<String>,
    },
    /// Write a file atomically (a temporary file renamed over it).
    WriteFile {
        /// The file.
        path: PathBuf,
        /// Its contents (never a secret).
        contents: String,
        /// Its permission bits.
        mode: u32,
        /// Its group (owner root), or root.
        group: Option<String>,
    },
    /// Create the `zefir-edge` network (labeled as Zefir's) unless it
    /// exists.
    EnsureEdgeNetwork,
    /// Run a program. `env` is passed to it only (the enrollment token).
    Run {
        /// The program.
        program: PathBuf,
        /// Its arguments (never a secret).
        args: Vec<String>,
        /// Environment variables for it, never shown.
        env: Vec<(String, EnrollToken)>,
    },
    /// Run `zefir-agent enroll` (the token through `ZEFIR_ENROLL_TOKEN`) and
    /// remember the enrolled node name for [`Action::WriteAgentConfig`].
    Enroll {
        /// The arguments of `zefir-agent`.
        args: Vec<String>,
        /// The token.
        token: EnrollToken,
    },
    /// Write the agent configuration with the node name given or just
    /// enrolled.
    WriteAgentConfig(AgentConfig),
}

/// The values of `/etc/zefir/agent.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentConfig {
    /// `data_dir`.
    pub data_dir: PathBuf,
    /// `node_name`, if given on the command line (else the enrolled name).
    pub node_name: Option<String>,
    /// `control_plane.url`.
    pub cp: String,
    /// `caddy.acme_email`.
    pub acme_email: Option<String>,
}

fn toml_string(value: &str) -> String {
    toml::Value::String(value.to_owned()).to_string()
}

impl AgentConfig {
    /// The file's contents, with `enrolled` as the node name when none was
    /// given.
    #[must_use]
    pub fn render(&self, enrolled: Option<&str>) -> String {
        let mut lines = vec![
            "# Written by `zefir install`; see docs/configuration.md#remote-agent.".to_owned(),
            format!(
                "data_dir = {}",
                toml_string(&self.data_dir.to_string_lossy())
            ),
        ];
        if let Some(name) = self.node_name.as_deref().or(enrolled) {
            lines.push(format!("node_name = {}", toml_string(name)));
        }
        lines.push(String::new());
        lines.push("[control_plane]".to_owned());
        lines.push(format!("url = {}", toml_string(&self.cp)));
        if let Some(email) = &self.acme_email {
            lines.push(String::new());
            lines.push("[caddy]".to_owned());
            lines.push(format!("acme_email = {}", toml_string(email)));
        }
        lines.join("\n") + "\n"
    }
}

/// The contents of `/etc/zefir/zefir.toml` (all-in-one). With a domain, the
/// dashboard and the API are published on `https://<domain>/` through Caddy
/// (`[auth] public_url`, `[proxy] socket`, `[dashboard] publish`; see
/// docs/dashboard.md#access-on-a-domain) and remote agents connect on
/// `<domain>:8444`.
#[must_use]
pub fn control_config(options: &InstallOptions) -> String {
    let mut lines = vec![
        "# Written by `zefir install`; see docs/configuration.md.".to_owned(),
        format!("listen = {}", toml_string(paths::CONTROL_LISTEN)),
        format!(
            "data_dir = {}",
            toml_string(&options.data_dir.to_string_lossy())
        ),
        format!("master_key_file = {}", toml_string(paths::MASTER_KEY)),
    ];
    if let Some(domain) = &options.domain {
        lines.extend([
            String::new(),
            "# The dashboard and the API on https://<domain>/, through Caddy.".to_owned(),
            "[auth]".to_owned(),
            format!(
                "public_url = {}",
                toml_string(&format!("https://{}", domain.as_str()))
            ),
            String::new(),
            "[proxy]".to_owned(),
            format!("socket = {}", toml_string(paths::CONTROL_SOCKET)),
            String::new(),
            "[dashboard]".to_owned(),
            "publish = true".to_owned(),
        ]);
    }
    lines.extend([
        String::new(),
        "[caddy]".to_owned(),
        format!(
            "admin_socket = {}",
            toml_string(&format!("{}/caddy-admin.sock", paths::CADDY_SOCKET_DIR))
        ),
    ]);
    if let Some(email) = &options.acme_email {
        lines.push(format!("acme_email = {}", toml_string(email)));
    }
    if let Some(domain) = &options.domain {
        lines.push(String::new());
        lines.push("# Remote agents enroll and connect here (docs/multi-server.md).".to_owned());
        lines.push("[grpc]".to_owned());
        lines.push("listen = \"0.0.0.0:8444\"".to_owned());
        lines.push(format!("server_names = [{}]", toml_string(domain.as_str())));
    }
    lines.join("\n") + "\n"
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CreateUser { name, .. } => write!(f, "create the system user `{name}`"),
            Self::CreateDir {
                path,
                mode,
                owner,
                group,
            } => {
                let owner = match (owner, group) {
                    (Some(owner), _) => owner.clone(),
                    (None, Some(group)) => format!("root:{group}"),
                    (None, None) => "root".to_owned(),
                };
                write!(
                    f,
                    "create {} (mode {mode:04o}, owner {owner})",
                    path.display()
                )
            }
            Self::WriteFile { path, mode, .. } => {
                write!(f, "write {} (mode {mode:04o})", path.display())
            }
            Self::EnsureEdgeNetwork => {
                write!(
                    f,
                    "create the Docker network `{}` if missing",
                    paths::EDGE_NETWORK
                )
            }
            Self::Run { program, args, env } => {
                for (key, value) in env {
                    write!(f, "{key}={value} ")?;
                }
                write!(f, "run {}", program.display())?;
                for arg in args {
                    write!(f, " {}", shell_quote(arg))?;
                }
                Ok(())
            }
            Self::Enroll { args, .. } => {
                write!(f, "run ZEFIR_ENROLL_TOKEN=<redacted> {}", paths::AGENT_BIN)?;
                for arg in args {
                    write!(f, " {}", shell_quote(arg))?;
                }
                Ok(())
            }
            Self::WriteAgentConfig(_) => write!(f, "write {} (mode 0640)", paths::AGENT_CONFIG),
        }
    }
}

/// A planned change, with a one-line description for the summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    /// What it achieves, in words.
    pub title: String,
    /// The change.
    pub action: Action,
}

impl Step {
    fn new(title: impl Into<String>, action: Action) -> Self {
        Self {
            title: title.into(),
            action,
        }
    }
}

/// The plan: its steps and what the operator should know.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallPlan {
    /// The changes, in order.
    pub steps: Vec<Step>,
    /// Notes for the summary (skipped steps, next steps).
    pub notes: Vec<String>,
}

fn run(program: &str, args: &[&str]) -> Action {
    Action::Run {
        program: PathBuf::from(program),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        env: Vec::new(),
    }
}

fn systemctl(args: &[&str]) -> Action {
    run("systemctl", args)
}

fn user() -> String {
    paths::SERVICE_USER.to_owned()
}

/// Plans the installation of `options` on a host described by `facts`.
/// Idempotent like `install.sh`: an existing user, configuration, master key
/// or enrolled identity is kept, an identical unit is not rewritten, an
/// existing Caddy container is reused.
///
/// # Errors
///
/// Returns a message when the enrollment needs a token or the CA fingerprint
/// that is missing.
pub fn plan_steps(options: &InstallOptions, facts: &HostFacts) -> Result<InstallPlan, String> {
    let mode = options.mode;
    let data_dir = options.data_dir.as_path();
    let mut plan = InstallPlan::default();

    if !facts.user_exists {
        plan.steps.push(Step::new(
            "Create the service user",
            Action::CreateUser {
                name: paths::SERVICE_USER.to_owned(),
                home: data_dir.to_path_buf(),
            },
        ));
    }
    plan.steps.push(Step::new(
        "Create the configuration directory",
        Action::CreateDir {
            path: PathBuf::from(paths::CONFIG_DIR),
            mode: 0o755,
            owner: None,
            group: None,
        },
    ));
    plan.steps.push(Step::new(
        "Create the data directory",
        Action::CreateDir {
            path: data_dir.to_path_buf(),
            mode: 0o750,
            owner: Some(user()),
            group: None,
        },
    ));

    let (unit_path, unit) = paths::unit(mode);
    if facts.units.get(&unit_path).map(String::as_str) == Some(unit) {
        plan.notes
            .push(format!("{} is up to date", unit_path.display()));
    } else {
        plan.steps.push(Step::new(
            "Install the systemd unit",
            Action::WriteFile {
                path: unit_path,
                contents: unit.to_owned(),
                mode: 0o644,
                group: None,
            },
        ));
    }
    if data_dir != Path::new(DEFAULT_DATA_DIR) {
        let drop_in = paths::data_dir_drop_in(mode);
        let contents = format!(
            "# Written by `zefir install`: the custom data directory.\n[Service]\nReadWritePaths={}\n",
            data_dir.display()
        );
        if facts.units.get(&drop_in) != Some(&contents) {
            plan.steps.push(Step::new(
                "Allow the service to write the custom data directory",
                Action::WriteFile {
                    path: drop_in,
                    contents,
                    mode: 0o644,
                    group: None,
                },
            ));
        }
    }

    plan_updater(&mut plan, facts, data_dir);
    plan_edge(&mut plan, facts, mode);

    match mode {
        Mode::AllInOne => plan_control_plane(&mut plan, options, facts),
        Mode::Agent => plan_agent(&mut plan, options, facts)?,
    }

    let service = paths::service(mode);
    plan.steps
        .push(Step::new("Reload systemd", systemctl(&["daemon-reload"])));
    plan.steps.push(Step::new(
        "Start the self-updater trigger",
        systemctl(&["enable", "--now", "zefir-updater.path"]),
    ));
    plan.steps.push(Step::new(
        format!("Enable {service} at boot"),
        systemctl(&["enable", service]),
    ));
    plan.steps.push(Step::new(
        format!("Start {service}"),
        systemctl(&["restart", service]),
    ));
    if mode == Mode::AllInOne {
        plan.notes.push(match &options.domain {
            Some(domain) => format!(
                "next: open https://{domain}/ and create the first administrator with the setup \
                 token printed at the end"
            ),
            None => format!(
                "next: without a domain the dashboard stays on {listen}: open it through an SSH \
                 tunnel and create the first administrator with the setup token printed at the end",
                listen = paths::CONTROL_LISTEN
            ),
        });
    }
    Ok(plan)
}

/// The self-updater (docs/updates.md): its units, the directory the service
/// writes requests to and the updater's own directory. Both directories are
/// owned by root, so the updater never writes where the `zefir` user could
/// plant a symlink; `/var/lib/zefir` is created first (as `systemd` would)
/// so a custom data directory does not leave it to root.
fn plan_updater(plan: &mut InstallPlan, facts: &HostFacts, data_dir: &Path) {
    if data_dir != Path::new(paths::STATE_DIR) {
        plan.steps.push(Step::new(
            "Create the service's state directory",
            Action::CreateDir {
                path: PathBuf::from(paths::STATE_DIR),
                mode: 0o750,
                owner: Some(user()),
                group: None,
            },
        ));
    }
    plan.steps.push(Step::new(
        "Create the update request directory",
        Action::CreateDir {
            path: PathBuf::from(paths::UPDATE_REQUEST_DIR),
            mode: 0o770,
            owner: None,
            group: Some(user()),
        },
    ));
    plan.steps.push(Step::new(
        "Create the self-updater's directory",
        Action::CreateDir {
            path: PathBuf::from(paths::UPDATER_DIR),
            mode: 0o2750,
            owner: None,
            group: Some(user()),
        },
    ));
    let missing: Vec<_> = paths::updater_units()
        .into_iter()
        .filter(|(path, contents)| facts.units.get(path).map(String::as_str) != Some(*contents))
        .collect();
    if missing.is_empty() {
        plan.notes
            .push("the self-updater units are up to date".to_owned());
    }
    for (path, contents) in missing {
        plan.steps.push(Step::new(
            "Install the self-updater unit",
            Action::WriteFile {
                path,
                contents: contents.to_owned(),
                mode: 0o644,
                group: None,
            },
        ));
    }
}

/// The arguments of `docker` that create and start Zefir's Caddy edge
/// container (`zefir-caddy`: ports 80, 443 and 443/udp, the Admin API on a
/// Unix socket under `/run/zefir/caddy`, restarted unless stopped). The
/// migration starts it the same way once nginx releases ports 80/443.
///
/// The socket is world-writable (`|0666`: Caddy creates it as root in the
/// container, and the `zefir` user must connect); its directory,
/// `0750 root:zefir`, keeps every other local user out. `caddy run --resume`
/// starts from the configuration Caddy autosaved in the `zefir-caddy-config`
/// volume, so routes survive a restart of the container or of the host.
#[must_use]
pub fn caddy_run_args() -> Vec<String> {
    let mount = format!("{}:/run/zefir", paths::CADDY_SOCKET_DIR);
    let label = format!("{}=caddy", super::facts::INFRA_LABEL);
    [
        "run",
        "--detach",
        "--name",
        paths::CADDY_CONTAINER,
        "--restart",
        "unless-stopped",
        "--label",
        label.as_str(),
        "--network",
        paths::EDGE_NETWORK,
        "--publish",
        "80:80",
        "--publish",
        "443:443",
        "--publish",
        "443:443/udp",
        "--volume",
        mount.as_str(),
        "--volume",
        "zefir-caddy-data:/data",
        "--volume",
        "zefir-caddy-config:/config",
        "--env",
        "CADDY_ADMIN=unix//run/zefir/caddy-admin.sock|0666",
        paths::CADDY_IMAGE,
        "caddy",
        "run",
        "--resume",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

/// The runtime directories (now, and at boot through `tmpfiles.d`), the
/// edge network and the Caddy container.
fn plan_edge(plan: &mut InstallPlan, facts: &HostFacts, mode: Mode) {
    plan.steps.push(Step::new(
        "Create the runtime directory",
        Action::CreateDir {
            path: PathBuf::from(paths::RUN_DIR),
            mode: 0o750,
            owner: Some(user()),
            group: None,
        },
    ));
    plan.steps.push(Step::new(
        "Create the Caddy Admin API socket directory (root and zefir only)",
        Action::CreateDir {
            path: PathBuf::from(paths::CADDY_SOCKET_DIR),
            mode: 0o750,
            owner: None,
            group: Some(user()),
        },
    ));
    let tmpfiles = paths::tmpfiles(mode);
    let tmpfiles_path = PathBuf::from(paths::TMPFILES);
    if facts.units.get(&tmpfiles_path) == Some(&tmpfiles) {
        plan.notes
            .push(format!("{} is up to date", paths::TMPFILES));
    } else {
        plan.steps.push(Step::new(
            "Recreate the runtime directories at boot (tmpfiles.d)",
            Action::WriteFile {
                path: tmpfiles_path,
                contents: tmpfiles,
                mode: 0o644,
                group: None,
            },
        ));
    }
    plan.steps.push(Step::new(
        "Create the edge network",
        Action::EnsureEdgeNetwork,
    ));
    if let Some(caddy) = facts.caddy_container() {
        plan_existing_caddy(plan, caddy);
    } else if web_ports_available(facts) {
        let args = caddy_run_args();
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        plan.steps.push(Step::new(
            "Start Caddy (ports 80 and 443, Admin API on a Unix socket)",
            run("docker", &args),
        ));
    } else {
        // `edge_blocker` refused every other case: nginx holds the ports and
        // the selected migration hands them over, then starts Caddy.
        plan.notes.push(
            "Caddy is not started yet: the migration starts it once nginx hands ports 80/443 over"
                .to_owned(),
        );
    }
}

/// Why the installation must stop before changing anything because Caddy
/// could not be started, or `None` when it can.
///
/// The Control Plane and the agent need the Caddy Admin API to start
/// (docs/networking.md), so an installation that cannot start Caddy leaves
/// a service that never runs. Caddy can start when no Caddy container exists
/// yet and ports 80 and 443 are free or Zefir's, or when nginx holds them and
/// `selection` migrates at least one container, which makes nginx hand them
/// over. The message names what holds each port and how to proceed.
#[must_use]
pub fn edge_blocker(
    facts: &HostFacts,
    mode: Mode,
    selection: &MigrationSelection,
) -> Option<String> {
    if facts.caddy_container().is_some() {
        return None;
    }
    let hands_over = !selection.is_empty() && selection.nginx().is_some();
    let nginx = facts
        .nginx()
        .map_or_else(|| "nginx".to_owned(), |host| format!("nginx on {host}"));
    let mut held_by_nginx = false;
    let held: Vec<String> = [80, 443]
        .into_iter()
        .filter_map(|port| {
            let who = match port_owner(facts, port) {
                PortOwner::Free | PortOwner::Zefir => return None,
                PortOwner::Nginx if hands_over => return None,
                PortOwner::Nginx => {
                    held_by_nginx = true;
                    nginx.clone()
                }
                PortOwner::Other(who) => who,
            };
            Some(format!("port {port} is held by {who}"))
        })
        .collect();
    if held.is_empty() {
        return None;
    }
    let service = match mode {
        Mode::AllInOne => "the Control Plane",
        Mode::Agent => "the agent",
    };
    let mut message = format!(
        "Caddy cannot be started, and {service} does not run without it: {}. Free ports 80 and 443 (stop or reconfigure what holds them) and run `zefir install` again",
        held.join("; ")
    );
    if held_by_nginx {
        let migratable = selection
            .plan()
            .candidates
            .iter()
            .any(zefir_domain::migration::Candidate::is_importable);
        if migratable {
            message.push_str(
                ", or migrate nginx's containers with `--migrate all` (or `--migrate <container>,…`; the migration screen of the terminal interface) so nginx hands ports 80/443 over to Caddy",
            );
        } else {
            message.push_str(
                " (no container can be migrated, so the migration cannot hand nginx's ports over)",
            );
        }
    }
    message.push('.');
    Some(message)
}

/// Why an existing Caddy container differs from the one [`caddy_run_args`]
/// creates (an older installer ran `caddy:2`, a floating tag, without
/// `--resume`), or `None` when it is current.
#[must_use]
pub fn caddy_outdated(caddy: &DiscoveredContainer) -> Option<String> {
    let mut why = Vec::new();
    if caddy.image != paths::CADDY_IMAGE {
        why.push(format!(
            "it runs `{}` instead of `{}`",
            caddy.image,
            paths::CADDY_IMAGE
        ));
    }
    let resumes = caddy
        .command
        .as_ref()
        .is_some_and(|c| c.iter().any(|a| a == "--resume"));
    if !resumes {
        why.push("it does not resume its configuration after a restart".to_owned());
    }
    (!why.is_empty()).then(|| why.join(" and "))
}

/// An existing Caddy container: kept when current; recreated when it is
/// outdated, running and Zefir's own (labeled); otherwise kept with a
/// warning.
///
/// Recreating it is safe for the routes: the old container already mounted
/// the `zefir-caddy-config` volume, where Caddy autosaves every configuration
/// change, and the new one starts with `--resume` from that autosave (the
/// dashboard route is also re-asserted by the Control Plane). The image is
/// pulled before the old container is removed, so a failed download leaves
/// it running.
fn plan_existing_caddy(plan: &mut InstallPlan, caddy: &DiscoveredContainer) {
    let name = paths::CADDY_CONTAINER;
    let Some(why) = caddy_outdated(caddy) else {
        plan.notes
            .push(format!("the Caddy container `{name}` exists: it is kept"));
        return;
    };
    let ours = caddy.labels.contains_key(super::facts::INFRA_LABEL);
    if !(ours && caddy.running) {
        let state = if ours {
            "stopped"
        } else {
            "not labeled as Zefir's"
        };
        plan.notes.push(format!(
            "the Caddy container `{name}` is outdated ({why}) but {state}: it is kept; \
             remove it (`docker rm -f {name}`) and run `zefir install` again to recreate it"
        ));
        return;
    }
    plan.steps.push(Step::new(
        format!("Download the Caddy image {}", paths::CADDY_IMAGE),
        run("docker", &["pull", paths::CADDY_IMAGE]),
    ));
    plan.steps.push(Step::new(
        format!("Remove the outdated Caddy container ({why})"),
        run("docker", &["rm", "--force", name]),
    ));
    let args = caddy_run_args();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    plan.steps.push(Step::new(
        "Start Caddy again (its routes resume from the autosaved configuration)",
        run("docker", &args),
    ));
}

fn plan_control_plane(plan: &mut InstallPlan, options: &InstallOptions, facts: &HostFacts) {
    let key = Path::new(paths::MASTER_KEY);
    if facts.exists(key) {
        plan.notes
            .push(format!("{} exists: it is kept", key.display()));
    } else {
        plan.steps.push(Step::new(
            "Generate the master key (back it up)",
            run(paths::CONTROL_BIN, &["keygen", "--out", paths::MASTER_KEY]),
        ));
        let owner = format!("{0}:{0}", paths::SERVICE_USER);
        plan.steps.push(Step::new(
            "Give the master key to the service user",
            run("chown", &[&owner, paths::MASTER_KEY]),
        ));
    }
    let config = Path::new(paths::CONTROL_CONFIG);
    if facts.exists(config) {
        plan.notes
            .push(format!("{} exists: it is kept", config.display()));
        if let Some(domain) = &options.domain {
            plan.notes.push(format!(
                "to publish the dashboard on {domain}, {} needs [auth] public_url = \"https://{domain}\", \
                 [proxy] socket = \"{}\" and [dashboard] publish = true \
                 (docs/dashboard.md#access-on-a-domain)",
                config.display(),
                paths::CONTROL_SOCKET
            ));
        }
    } else {
        plan.steps.push(Step::new(
            "Write the Control Plane configuration",
            Action::WriteFile {
                path: config.to_path_buf(),
                contents: control_config(options),
                mode: 0o640,
                group: Some(user()),
            },
        ));
    }
}

fn plan_agent(
    plan: &mut InstallPlan,
    options: &InstallOptions,
    facts: &HostFacts,
) -> Result<(), String> {
    let Some(enrollment) = &options.enrollment else {
        return Err("agent mode needs --cp".to_owned());
    };
    let enrolled = facts.exists(&paths::node_cert(&options.data_dir));
    if enrolled && !enrollment.force {
        plan.notes.push(
            "this node is already enrolled: enrollment is skipped (--force enrolls it again)"
                .to_owned(),
        );
    } else {
        let token = enrollment
            .token
            .clone()
            .ok_or("the enrollment token is missing: set ZEFIR_ENROLL_TOKEN (or --token)")?;
        let ca = enrollment
            .ca_sha256
            .as_deref()
            .ok_or("--ca-sha256 is missing")?;
        let mut args: Vec<String> = [
            "enroll",
            "--cp",
            &enrollment.cp,
            "--ca-sha256",
            ca,
            "--config",
            paths::AGENT_CONFIG,
        ]
        .map(str::to_owned)
        .to_vec();
        if let Some(name) = &enrollment.name {
            args.extend(["--name".to_owned(), name.as_str().to_owned()]);
        }
        if !enrollment.tags.is_empty() {
            let tags: Vec<&str> = enrollment.tags.iter().map(NodeTag::as_str).collect();
            args.extend(["--tags".to_owned(), tags.join(",")]);
        }
        if enrollment.force {
            args.push("--force".to_owned());
        }
        plan.steps.push(Step::new(
            "Enroll this node with the Control Plane",
            Action::Enroll { args, token },
        ));
        let owner = format!("{0}:{0}", paths::SERVICE_USER);
        let data_dir = options.data_dir.to_string_lossy().into_owned();
        plan.steps.push(Step::new(
            "Give the node identity to the service user",
            run("chown", &["-R", &owner, &data_dir]),
        ));
    }
    if facts.exists(Path::new(paths::AGENT_CONFIG)) {
        plan.notes
            .push(format!("{} exists: it is kept", paths::AGENT_CONFIG));
    } else {
        plan.steps.push(Step::new(
            "Write the agent configuration",
            Action::WriteAgentConfig(AgentConfig {
                data_dir: options.data_dir.clone(),
                node_name: enrollment.name.as_ref().map(|n| n.as_str().to_owned()),
                cp: enrollment.cp.clone(),
                acme_email: options.acme_email.clone(),
            }),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::install::facts::tests::{container, facts};
    use crate::install::options::RawOptions;

    const CA: &str = "3b1f8c0a9d2e4f6071829a3b4c5d6e7f8091a2b3c4d5e6f708192a3b4c5d6e7f";

    fn all_in_one() -> InstallOptions {
        InstallOptions::from_raw(&RawOptions {
            mode: Some(Mode::AllInOne),
            domain: "cp.example.com".into(),
            acme_email: "ops@example.com".into(),
            ..RawOptions::default()
        })
        .unwrap()
    }

    fn agent(token: &str) -> InstallOptions {
        InstallOptions::from_raw(&RawOptions {
            mode: Some(Mode::Agent),
            cp: "https://cp.example.com:8444".into(),
            token: token.into(),
            ca_sha256: CA.into(),
            name: "edge-1".into(),
            tags: "prod".into(),
            ..RawOptions::default()
        })
        .unwrap()
    }

    fn titles(plan: &InstallPlan) -> Vec<&str> {
        plan.steps.iter().map(|s| s.title.as_str()).collect()
    }

    #[test]
    fn plans_a_fresh_all_in_one_install() {
        let plan = plan_steps(&all_in_one(), &facts()).unwrap();
        assert_eq!(
            titles(&plan),
            [
                "Create the service user",
                "Create the configuration directory",
                "Create the data directory",
                "Install the systemd unit",
                "Create the update request directory",
                "Create the self-updater's directory",
                "Install the self-updater unit",
                "Install the self-updater unit",
                "Create the runtime directory",
                "Create the Caddy Admin API socket directory (root and zefir only)",
                "Recreate the runtime directories at boot (tmpfiles.d)",
                "Create the edge network",
                "Start Caddy (ports 80 and 443, Admin API on a Unix socket)",
                "Generate the master key (back it up)",
                "Give the master key to the service user",
                "Write the Control Plane configuration",
                "Reload systemd",
                "Start the self-updater trigger",
                "Enable zefir-control at boot",
                "Start zefir-control",
            ]
        );
        let Action::WriteFile { path, contents, .. } = &plan.steps[3].action else {
            panic!("not a unit");
        };
        assert_eq!(path, Path::new("/etc/systemd/system/zefir-control.service"));
        assert!(contents.contains("ExecStart=/usr/local/bin/zefir-control --config /etc/zefir/zefir.toml serve --with-agent"));
        assert!(plan.notes.iter().any(|n| n.contains("setup token")));
    }

    /// The configuration of an all-in-one install on a domain; zefir-control's
    /// tests load these files with its own parser and validation.
    const GOLDEN_DOMAIN: &str = include_str!("../../tests/golden/zefir-domain.toml");
    /// The same with `--no-domain` and no ACME email.
    const GOLDEN_NO_DOMAIN: &str = include_str!("../../tests/golden/zefir-no-domain.toml");

    #[test]
    fn renders_the_control_plane_configuration() {
        assert_eq!(control_config(&all_in_one()), GOLDEN_DOMAIN);
        let bare = InstallOptions::from_raw(&RawOptions {
            mode: Some(Mode::AllInOne),
            no_domain: true,
            ..RawOptions::default()
        })
        .unwrap();
        assert_eq!(control_config(&bare), GOLDEN_NO_DOMAIN);
        for golden in [GOLDEN_DOMAIN, GOLDEN_NO_DOMAIN] {
            toml::from_str::<toml::Table>(golden).unwrap();
        }
        // The dashboard's socket is in the directory Caddy mounts.
        assert!(paths::CONTROL_SOCKET.starts_with(paths::CONTROL_SOCKET_DIR));
    }

    #[test]
    fn the_next_step_depends_on_the_domain() {
        let plan = plan_steps(&all_in_one(), &facts()).unwrap();
        let next = plan.notes.iter().find(|n| n.starts_with("next:")).unwrap();
        assert!(next.contains("open https://cp.example.com/"), "{next}");
        assert!(!next.contains("SSH"), "{next}");
        let bare = InstallOptions::from_raw(&RawOptions {
            mode: Some(Mode::AllInOne),
            no_domain: true,
            ..RawOptions::default()
        })
        .unwrap();
        let plan = plan_steps(&bare, &facts()).unwrap();
        let next = plan.notes.iter().find(|n| n.starts_with("next:")).unwrap();
        assert!(next.contains("SSH tunnel"), "{next}");

        // A kept configuration is not changed: say how to publish.
        let mut host = facts();
        host.existing.insert(PathBuf::from(paths::CONTROL_CONFIG));
        let plan = plan_steps(&all_in_one(), &host).unwrap();
        assert!(
            plan.notes
                .iter()
                .any(|n| n.contains("[dashboard] publish = true")),
            "{:?}",
            plan.notes
        );
    }

    #[test]
    fn installs_the_self_updater_in_both_modes() {
        for options in [all_in_one(), agent("zfe_x")] {
            let plan = plan_steps(&options, &facts()).unwrap();
            let dir = |path: &str| {
                plan.steps.iter().find_map(|step| match &step.action {
                    Action::CreateDir {
                        path: p,
                        mode,
                        owner,
                        group,
                    } if p == Path::new(path) => Some((*mode, owner.clone(), group.clone())),
                    _ => None,
                })
            };
            assert_eq!(
                dir(paths::UPDATE_REQUEST_DIR),
                Some((0o770, None, Some("zefir".to_owned()))),
                "root:zefir: the service writes requests, root owns the directory"
            );
            assert_eq!(
                dir(paths::UPDATER_DIR),
                Some((0o2750, None, Some("zefir".to_owned()))),
                "setgid: status.json is readable by the service"
            );
            for (unit, contents) in paths::updater_units() {
                assert!(
                    plan.steps.iter().any(|step| matches!(
                        &step.action,
                        Action::WriteFile { path, contents: c, mode: 0o644, .. }
                            if *path == unit && c == contents
                    )),
                    "{} is installed",
                    unit.display()
                );
            }
            let trigger = plan
                .steps
                .iter()
                .position(|s| s.title == "Start the self-updater trigger")
                .unwrap();
            let reload = plan
                .steps
                .iter()
                .position(|s| s.title == "Reload systemd")
                .unwrap();
            assert!(trigger > reload, "after the units are loaded");
            assert_eq!(
                plan.steps[trigger].action,
                systemctl(&["enable", "--now", "zefir-updater.path"])
            );
            assert!(
                !titles(&plan).contains(&"Create the service's state directory"),
                "the data directory is the state directory"
            );
        }
    }

    #[test]
    fn a_custom_data_dir_still_gets_the_state_directory_first() {
        let options = InstallOptions::from_raw(&RawOptions {
            mode: Some(Mode::AllInOne),
            domain: "cp.example.com".into(),
            data_dir: "/srv/zefir".into(),
            ..RawOptions::default()
        })
        .unwrap();
        let plan = plan_steps(&options, &facts()).unwrap();
        let state = titles(&plan)
            .iter()
            .position(|t| *t == "Create the service's state directory")
            .unwrap();
        let request = titles(&plan)
            .iter()
            .position(|t| *t == "Create the update request directory")
            .unwrap();
        assert!(state < request);
        assert_eq!(
            plan.steps[state].action,
            Action::CreateDir {
                path: PathBuf::from("/var/lib/zefir"),
                mode: 0o750,
                owner: Some("zefir".to_owned()),
                group: None,
            }
        );
    }

    #[test]
    fn a_rerun_keeps_what_exists() {
        let mut host = facts();
        host.user_exists = true;
        let (unit, contents) = paths::unit(Mode::AllInOne);
        host.units.insert(unit, contents.to_owned());
        for (unit, contents) in paths::updater_units() {
            host.units.insert(unit, contents.to_owned());
        }
        host.existing.insert(PathBuf::from(paths::MASTER_KEY));
        host.existing.insert(PathBuf::from(paths::CONTROL_CONFIG));
        host.units.insert(
            PathBuf::from(paths::TMPFILES),
            paths::tmpfiles(Mode::AllInOne),
        );
        host.docker = Ok(vec![current_caddy()]);
        let plan = plan_steps(&all_in_one(), &host).unwrap();
        assert_eq!(
            titles(&plan),
            [
                "Create the configuration directory",
                "Create the data directory",
                "Create the update request directory",
                "Create the self-updater's directory",
                "Create the runtime directory",
                "Create the Caddy Admin API socket directory (root and zefir only)",
                "Create the edge network",
                "Reload systemd",
                "Start the self-updater trigger",
                "Enable zefir-control at boot",
                "Start zefir-control",
            ]
        );
        assert_eq!(plan.notes.len(), 8, "{:?}", plan.notes);
    }

    /// The Caddy container this installer creates.
    fn current_caddy() -> DiscoveredContainer {
        let mut caddy = container("zefir-caddy", paths::CADDY_IMAGE, &[80, 443]);
        caddy
            .labels
            .insert("dev.zefir.infra".into(), "caddy".into());
        caddy.command = Some(["caddy", "run", "--resume"].map(str::to_owned).to_vec());
        caddy
    }

    /// The Caddy container installers before plan 0004 created.
    fn old_caddy() -> DiscoveredContainer {
        let mut caddy = current_caddy();
        caddy.image = "caddy:2".into();
        caddy.command = Some(["caddy", "run"].map(str::to_owned).to_vec());
        caddy
    }

    #[test]
    fn detects_an_outdated_caddy_container() {
        assert_eq!(caddy_outdated(&current_caddy()), None);
        assert_eq!(
            caddy_outdated(&old_caddy()).unwrap(),
            "it runs `caddy:2` instead of `caddy:2.11` and it does not resume its configuration after a restart"
        );
        let mut default_command = current_caddy();
        default_command.command = None;
        assert_eq!(
            caddy_outdated(&default_command).unwrap(),
            "it does not resume its configuration after a restart"
        );
        let mut floating = current_caddy();
        floating.image = "caddy:latest".into();
        assert_eq!(
            caddy_outdated(&floating).unwrap(),
            "it runs `caddy:latest` instead of `caddy:2.11`"
        );
    }

    #[test]
    fn recreates_an_outdated_caddy_container_after_pulling_its_image() {
        let mut host = facts();
        host.docker = Ok(vec![old_caddy()]);
        let plan = plan_steps(&all_in_one(), &host).unwrap();
        let docker: Vec<String> = plan
            .steps
            .iter()
            .filter_map(|s| match &s.action {
                Action::Run { program, args, .. } if program == Path::new("docker") => {
                    Some(args[0].clone())
                }
                _ => None,
            })
            .collect();
        // Pull first: a failed download leaves the old container running.
        assert_eq!(docker, ["pull", "rm", "run"]);
        let at = |prefix: &str| {
            plan.steps
                .iter()
                .position(|s| s.title.starts_with(prefix))
                .unwrap()
        };
        assert!(at("Download the Caddy image") < at("Remove the outdated Caddy container"));
        assert!(at("Remove the outdated Caddy container") < at("Start Caddy again"));
        assert_eq!(
            plan.steps[at("Remove")].action.to_string(),
            "run docker rm --force zefir-caddy"
        );
        let Action::Run { args, .. } = &plan.steps[at("Start Caddy again")].action else {
            panic!("not a run");
        };
        assert_eq!(*args, caddy_run_args());
        assert!(!plan.notes.iter().any(|n| n.contains("zefir-caddy")));
    }

    #[test]
    fn keeps_an_outdated_caddy_container_it_does_not_own_or_that_is_stopped() {
        let mut foreign = old_caddy();
        foreign.labels.clear();
        let mut stopped = old_caddy();
        stopped.running = false;
        for (caddy, state) in [(foreign, "not labeled as Zefir's"), (stopped, "stopped")] {
            let mut host = facts();
            host.docker = Ok(vec![caddy]);
            let plan = plan_steps(&all_in_one(), &host).unwrap();
            assert!(
                !titles(&plan)
                    .iter()
                    .any(|t| t.contains("Caddy") && !t.contains("socket")),
                "{:?}",
                titles(&plan)
            );
            let note = plan
                .notes
                .iter()
                .find(|n| n.contains("is outdated"))
                .unwrap();
            assert!(note.contains(state), "{note}");
            assert!(note.contains("docker rm -f zefir-caddy"), "{note}");
        }
    }

    #[test]
    fn only_root_and_zefir_reach_the_caddy_admin_socket() {
        for options in [all_in_one(), agent("zfe_secret")] {
            let plan = plan_steps(&options, &facts()).unwrap();
            let socket_dir = plan
                .steps
                .iter()
                .find_map(|s| match &s.action {
                    Action::CreateDir { path, .. }
                        if path == Path::new(paths::CADDY_SOCKET_DIR) =>
                    {
                        Some(s.action.clone())
                    }
                    _ => None,
                })
                .unwrap();
            assert_eq!(
                socket_dir,
                Action::CreateDir {
                    path: PathBuf::from("/run/zefir/caddy"),
                    mode: 0o750,
                    owner: None,
                    group: Some("zefir".into()),
                }
            );
            assert_eq!(
                socket_dir.to_string(),
                "create /run/zefir/caddy (mode 0750, owner root:zefir)"
            );
            // Recreated with the same modes at boot, before Docker restarts
            // Caddy (it would create a missing mount source 0755 root).
            let tmpfiles = plan
                .steps
                .iter()
                .find_map(|s| match &s.action {
                    Action::WriteFile {
                        path,
                        contents,
                        mode,
                        ..
                    } if path == Path::new("/etc/tmpfiles.d/zefir.conf") => {
                        assert_eq!(*mode, 0o644);
                        Some(contents.clone())
                    }
                    _ => None,
                })
                .unwrap();
            assert!(tmpfiles.contains("\nd /run/zefir 0750 zefir zefir -\n"));
            assert!(tmpfiles.contains("\nd /run/zefir/caddy 0750 root zefir -\n"));
            assert_eq!(
                tmpfiles.contains("d /run/zefir/caddy/control 0750 zefir zefir -\n"),
                options.mode == Mode::AllInOne,
                "the proxy socket directory is the Control Plane's"
            );
        }

        // The socket itself must stay connectable by `zefir` (Caddy creates
        // it as root): the directory is the gate.
        let args = caddy_run_args();
        assert!(args.contains(&"CADDY_ADMIN=unix//run/zefir/caddy-admin.sock|0666".to_owned()));
        assert!(args.contains(&"/run/zefir/caddy:/run/zefir".to_owned()));
        assert!(
            !args.iter().any(|a| a.contains("2019")),
            "no TCP admin listener"
        );
    }

    #[test]
    fn caddy_is_pinned_and_resumes_its_configuration() {
        let args = caddy_run_args();
        assert_eq!(paths::CADDY_IMAGE, "caddy:2.11");
        assert_eq!(
            args[args.len() - 4..],
            ["caddy:2.11", "caddy", "run", "--resume"].map(str::to_owned)
        );
        assert!(args.contains(&"zefir-caddy-config:/config".to_owned()));
        assert_eq!(
            zefir_adapters::test_support::CADDY,
            paths::CADDY_IMAGE,
            "the integration tests run the shipped image"
        );
    }

    /// The selection of `choice` on `host` (nginx where it runs).
    fn selection(host: &HostFacts, choice: &str) -> MigrationSelection {
        let nginx = host.nginx();
        let plan = crate::install::migrate::plan(host, nginx.as_ref(), None);
        crate::install::migrate::select(
            plan,
            &crate::install::options::MigrateChoice::parse(choice).unwrap(),
            nginx,
            std::num::NonZeroU16::new(8080).unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn caddy_starts_on_free_or_zefir_ports() {
        let host = facts();
        assert_eq!(
            edge_blocker(&host, Mode::AllInOne, &selection(&host, "none")),
            None
        );
        // An existing Caddy edge is reused, whoever holds the ports.
        let mut host = facts();
        host.docker = Ok(vec![
            container(paths::CADDY_CONTAINER, paths::CADDY_IMAGE, &[80, 443]),
            container("other", "acme/other:1", &[8080]),
        ]);
        assert_eq!(
            edge_blocker(&host, Mode::Agent, &selection(&host, "none")),
            None
        );
    }

    #[test]
    fn nginx_on_the_web_ports_needs_a_migration_that_hands_them_over() {
        let mut host = facts();
        host.docker = Ok(vec![
            container("edge", "nginx:1.27", &[80, 443]),
            container("api", "acme/api:1", &[]),
        ]);
        let blocker = edge_blocker(&host, Mode::AllInOne, &selection(&host, "none")).unwrap();
        assert!(
            blocker.starts_with(
                "Caddy cannot be started, and the Control Plane does not run without it: \
                 port 80 is held by nginx on container `edge`; port 443 is held by nginx on \
                 container `edge`. Free ports 80 and 443"
            ),
            "{blocker}"
        );
        assert!(blocker.contains("`--migrate all`"), "{blocker}");
        // Migrating a container makes nginx hand the ports over.
        assert_eq!(
            edge_blocker(&host, Mode::AllInOne, &selection(&host, "api")),
            None
        );
    }

    #[test]
    fn nginx_without_migratable_containers_cannot_hand_the_ports_over() {
        let mut host = facts();
        host.docker = Ok(vec![container("edge", "nginx:1.27", &[80, 443])]);
        let blocker = edge_blocker(&host, Mode::Agent, &selection(&host, "all")).unwrap();
        assert!(
            blocker.contains("the agent does not run without it"),
            "{blocker}"
        );
        assert!(!blocker.contains("--migrate"), "{blocker}");
        assert!(blocker.ends_with(
            "(no container can be migrated, so the migration cannot hand nginx's ports over)."
        ));
    }

    #[test]
    fn another_owner_of_a_web_port_blocks_even_with_a_migration() {
        let mut host = facts();
        host.docker = Ok(vec![
            container("traefik", "traefik:3", &[443]),
            container("api", "acme/api:1", &[]),
        ]);
        host.host_nginx = true;
        host.listeners = vec![zefir_domain::ports::HostListener {
            address: "0.0.0.0".parse().unwrap(),
            port: 80,
            process: Some("nginx".into()),
        }];
        // nginx hands port 80 over, but nothing frees 443.
        let blocker = edge_blocker(&host, Mode::AllInOne, &selection(&host, "api")).unwrap();
        assert!(
            blocker.contains(": port 443 is held by container `traefik`. Free ports 80 and 443"),
            "{blocker}"
        );
        assert!(!blocker.contains("--migrate"), "{blocker}");
    }

    #[test]
    fn caddy_waits_when_nginx_holds_the_web_ports() {
        let mut host = facts();
        host.docker = Ok(vec![container("edge", "nginx:1.27", &[80, 443])]);
        let plan = plan_steps(&all_in_one(), &host).unwrap();
        assert!(!titles(&plan).iter().any(|t| t.starts_with("Start Caddy")));
        assert!(
            plan.notes
                .iter()
                .any(|n| n.starts_with("Caddy is not started"))
        );
    }

    #[test]
    fn plans_an_agent_enrollment() {
        let plan = plan_steps(&agent("zfe_secret"), &facts()).unwrap();
        let titles = titles(&plan);
        let enroll = titles
            .iter()
            .position(|t| *t == "Enroll this node with the Control Plane")
            .unwrap();
        assert_eq!(
            titles[enroll + 1],
            "Give the node identity to the service user"
        );
        assert_eq!(titles[enroll + 2], "Write the agent configuration");
        assert_eq!(titles.last(), Some(&"Start zefir-agent"));
        let Action::Enroll { args, token } = &plan.steps[enroll].action else {
            panic!("not an enrollment");
        };
        assert_eq!(token.expose(), "zfe_secret");
        assert_eq!(
            args.join(" "),
            format!(
                "enroll --cp https://cp.example.com:8444 --ca-sha256 {CA} --config /etc/zefir/agent.toml --name edge-1 --tags prod"
            )
        );
        // The summary never shows the token.
        for step in &plan.steps {
            assert!(!step.action.to_string().contains("zfe_secret"));
            assert!(!format!("{step:?}").contains("zfe_secret"));
        }
        assert_eq!(
            plan.steps[enroll].action.to_string(),
            format!(
                "run ZEFIR_ENROLL_TOKEN=<redacted> /usr/local/bin/zefir-agent enroll --cp https://cp.example.com:8444 --ca-sha256 {CA} --config /etc/zefir/agent.toml --name edge-1 --tags prod"
            )
        );
    }

    #[test]
    fn enrollment_needs_the_token_and_fingerprint_unless_enrolled() {
        assert!(
            plan_steps(&agent(""), &facts())
                .unwrap_err()
                .contains("ZEFIR_ENROLL_TOKEN")
        );
        let mut options = agent("zfe_secret");
        options.enrollment.as_mut().unwrap().ca_sha256 = None;
        assert_eq!(
            plan_steps(&options, &facts()).unwrap_err(),
            "--ca-sha256 is missing"
        );

        let mut host = facts();
        host.existing
            .insert(paths::node_cert(Path::new(DEFAULT_DATA_DIR)));
        host.existing.insert(PathBuf::from(paths::AGENT_CONFIG));
        let plan = plan_steps(&agent(""), &host).unwrap();
        assert!(!titles(&plan).iter().any(|t| t.starts_with("Enroll")));
        assert!(
            !titles(&plan)
                .iter()
                .any(|t| t.starts_with("Write the agent"))
        );
        let mut force = agent("");
        force.enrollment.as_mut().unwrap().force = true;
        assert!(plan_steps(&force, &host).is_err());
    }

    #[test]
    fn renders_the_agent_configuration() {
        let config = AgentConfig {
            data_dir: PathBuf::from("/srv/zefir"),
            node_name: None,
            cp: "https://cp.example.com:8444".into(),
            acme_email: Some("ops@example.com".into()),
        };
        assert_eq!(
            config.render(Some("edge-7")),
            "# Written by `zefir install`; see docs/configuration.md#remote-agent.\n\
             data_dir = \"/srv/zefir\"\n\
             node_name = \"edge-7\"\n\
             \n[control_plane]\nurl = \"https://cp.example.com:8444\"\n\
             \n[caddy]\nacme_email = \"ops@example.com\"\n"
        );
        assert!(!config.render(None).contains("node_name"));
        toml::from_str::<toml::Table>(&config.render(None)).unwrap();
    }

    #[test]
    fn a_custom_data_dir_gets_a_drop_in() {
        let mut options = all_in_one();
        options.data_dir = PathBuf::from("/srv/zefir");
        let plan = plan_steps(&options, &facts()).unwrap();
        let drop_in = plan
            .steps
            .iter()
            .find_map(|s| match &s.action {
                Action::WriteFile { path, contents, .. }
                    if path.ends_with("zefir-control.service.d/data-dir.conf") =>
                {
                    Some(contents.clone())
                }
                _ => None,
            })
            .unwrap();
        assert!(drop_in.contains("ReadWritePaths=/srv/zefir\n"));
        assert!(control_config(&options).contains("data_dir = \"/srv/zefir\""));
    }

    #[test]
    fn the_shipped_units_are_embedded() {
        assert!(paths::AGENT_UNIT.contains("ExecStart=/usr/local/bin/zefir-agent run"));
        assert!(paths::CONTROL_UNIT.contains("User=zefir"));
        assert!(paths::CONTROL_UNIT.contains("ReadWritePaths=/var/lib/zefir /run/zefir"));
    }
}
