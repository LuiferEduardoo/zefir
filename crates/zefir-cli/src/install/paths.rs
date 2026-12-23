//! The files, units and names the installer manages (the same as
//! `deploy/install.sh`).

use std::path::{Path, PathBuf};

use super::options::Mode;

/// The agent binary.
pub const AGENT_BIN: &str = "/usr/local/bin/zefir-agent";
/// The Control Plane binary.
pub const CONTROL_BIN: &str = "/usr/local/bin/zefir-control";
/// The configuration directory.
pub const CONFIG_DIR: &str = "/etc/zefir";
/// The agent's configuration.
pub const AGENT_CONFIG: &str = "/etc/zefir/agent.toml";
/// The Control Plane's configuration.
pub const CONTROL_CONFIG: &str = "/etc/zefir/zefir.toml";
/// The Control Plane's master key.
pub const MASTER_KEY: &str = "/etc/zefir/master.key";
/// The runtime directory (`RuntimeDirectory=zefir` of both units).
pub const RUN_DIR: &str = "/run/zefir";
/// The directory of the Caddy Admin API socket, bind-mounted into the Caddy
/// container as `/run/zefir`. Mode `0750`, `root:zefir`: the socket inside
/// is world-writable (Caddy creates it as root), so this directory is what
/// keeps other local users away from the Admin API.
pub const CADDY_SOCKET_DIR: &str = "/run/zefir/caddy";
/// The directory of the Control Plane's proxy socket (`[proxy] socket`),
/// inside [`CADDY_SOCKET_DIR`] so Caddy reaches it through the same mount.
pub const CONTROL_SOCKET_DIR: &str = "/run/zefir/caddy/control";
/// The Control Plane's proxy-only socket (`[proxy] socket`): Caddy dials it
/// as `unix//run/zefir/control/http.sock` through its `/run/zefir` mount.
pub const CONTROL_SOCKET: &str = "/run/zefir/caddy/control/http.sock";
/// The Control Plane's loopback listener (`listen`).
pub const CONTROL_LISTEN: &str = "127.0.0.1:8443";
/// The file under the data directory holding the first-run setup token
/// while no user exists (written by `zefir-control`).
pub const SETUP_TOKEN_FILE: &str = "setup-token";
/// The `tmpfiles.d` entry that recreates the runtime directories at boot,
/// before Docker restarts the Caddy container.
pub const TMPFILES: &str = "/etc/tmpfiles.d/zefir.conf";
/// The system user both services run as.
pub const SERVICE_USER: &str = "zefir";
/// The Caddy edge container.
pub const CADDY_CONTAINER: &str = "zefir-caddy";
/// The Caddy image: a pinned minor version, bumped with releases (the proxy
/// listener and the dashboard route are tested against it).
pub const CADDY_IMAGE: &str = "caddy:2.11";
/// The edge network public services and Caddy share.
pub const EDGE_NETWORK: &str = "zefir-edge";
/// The agent's systemd unit, as shipped in `deploy/systemd/`.
pub const AGENT_UNIT: &str = include_str!("../../../../deploy/systemd/zefir-agent.service");
/// The Control Plane's systemd unit, as shipped in `deploy/systemd/`.
pub const CONTROL_UNIT: &str = include_str!("../../../../deploy/systemd/zefir-control.service");

/// The self-updater's trigger, as shipped in `deploy/systemd/`.
pub const UPDATER_PATH_UNIT: &str = include_str!("../../../../deploy/systemd/zefir-updater.path");
/// The self-updater's privileged oneshot service, as shipped in
/// `deploy/systemd/`.
pub const UPDATER_SERVICE_UNIT: &str =
    include_str!("../../../../deploy/systemd/zefir-updater.service");
/// The directory the services write update requests to (`0770 root:zefir`,
/// under the `StateDirectory=zefir` both units have, whatever `data_dir`
/// says; see docs/updates.md).
pub const UPDATE_REQUEST_DIR: &str = "/var/lib/zefir/update";
/// The always-present state directory of both units.
pub const STATE_DIR: &str = "/var/lib/zefir";
/// The updater's own directory (`2750 root:zefir`): `status.json`, staging.
pub const UPDATER_DIR: &str = "/var/lib/zefir-updater";

/// The self-updater's unit files and their contents.
#[must_use]
pub fn updater_units() -> [(PathBuf, &'static str); 2] {
    [
        (
            PathBuf::from("/etc/systemd/system/zefir-updater.path"),
            UPDATER_PATH_UNIT,
        ),
        (
            PathBuf::from("/etc/systemd/system/zefir-updater.service"),
            UPDATER_SERVICE_UNIT,
        ),
    ]
}

/// The systemd service of `mode`.
#[must_use]
pub const fn service(mode: Mode) -> &'static str {
    match mode {
        Mode::AllInOne => "zefir-control",
        Mode::Agent => "zefir-agent",
    }
}

/// The binary `mode` runs.
#[must_use]
pub fn binary(mode: Mode) -> &'static Path {
    Path::new(match mode {
        Mode::AllInOne => CONTROL_BIN,
        Mode::Agent => AGENT_BIN,
    })
}

/// The unit file of `mode` and its contents.
#[must_use]
pub fn unit(mode: Mode) -> (PathBuf, &'static str) {
    let contents = match mode {
        Mode::AllInOne => CONTROL_UNIT,
        Mode::Agent => AGENT_UNIT,
    };
    (
        PathBuf::from(format!("/etc/systemd/system/{}.service", service(mode))),
        contents,
    )
}

/// The contents of [`TMPFILES`] for `mode`: `/run` is a tmpfs, and Docker
/// would otherwise create a missing bind-mount source as `root` with mode
/// `0755` when it restarts the Caddy container at boot.
#[must_use]
pub fn tmpfiles(mode: Mode) -> String {
    let mut lines = vec![
        "# Written by `zefir install`: Zefir's runtime directories, recreated at boot".to_owned(),
        "# before Docker restarts the Caddy container (see docs/security.md).".to_owned(),
        format!("d {RUN_DIR} 0750 {SERVICE_USER} {SERVICE_USER} -"),
        format!("d {CADDY_SOCKET_DIR} 0750 root {SERVICE_USER} -"),
    ];
    if mode == Mode::AllInOne {
        lines.push(format!(
            "d {CONTROL_SOCKET_DIR} 0750 {SERVICE_USER} {SERVICE_USER} -"
        ));
    }
    lines.join("\n") + "\n"
}

/// The drop-in that adds a custom data directory to the unit's writable
/// paths.
#[must_use]
pub fn data_dir_drop_in(mode: Mode) -> PathBuf {
    PathBuf::from(format!(
        "/etc/systemd/system/{}.service.d/data-dir.conf",
        service(mode)
    ))
}

/// The node certificate of an enrolled agent.
#[must_use]
pub fn node_cert(data_dir: &Path) -> PathBuf {
    data_dir.join("tls/node.pem")
}

/// Every file whose existence the installer checks.
#[must_use]
pub fn watched(data_dir: &Path) -> Vec<PathBuf> {
    [
        AGENT_BIN,
        CONTROL_BIN,
        AGENT_CONFIG,
        CONTROL_CONFIG,
        MASTER_KEY,
    ]
    .into_iter()
    .map(PathBuf::from)
    .chain([node_cert(data_dir)])
    .collect()
}

/// The unit files (and drop-ins, and the [`TMPFILES`] entry) whose contents
/// the installer compares.
#[must_use]
pub fn unit_files() -> Vec<PathBuf> {
    [Mode::AllInOne, Mode::Agent]
        .into_iter()
        .flat_map(|mode| [unit(mode).0, data_dir_drop_in(mode)])
        .chain(updater_units().map(|(path, _)| path))
        .chain([PathBuf::from(TMPFILES)])
        .collect()
}
