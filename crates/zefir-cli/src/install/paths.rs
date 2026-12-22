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
/// container as `/run/zefir`.
pub const CADDY_SOCKET_DIR: &str = "/run/zefir/caddy";
/// The system user both services run as.
pub const SERVICE_USER: &str = "zefir";
/// The Caddy edge container.
pub const CADDY_CONTAINER: &str = "zefir-caddy";
/// The Caddy image.
pub const CADDY_IMAGE: &str = "caddy:2";
/// The edge network public services and Caddy share.
pub const EDGE_NETWORK: &str = "zefir-edge";
/// The agent's systemd unit, as shipped in `deploy/systemd/`.
pub const AGENT_UNIT: &str = include_str!("../../../../deploy/systemd/zefir-agent.service");
/// The Control Plane's systemd unit, as shipped in `deploy/systemd/`.
pub const CONTROL_UNIT: &str = include_str!("../../../../deploy/systemd/zefir-control.service");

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

/// The unit files (and drop-ins) whose contents the installer compares.
#[must_use]
pub fn unit_files() -> Vec<PathBuf> {
    [Mode::AllInOne, Mode::Agent]
        .into_iter()
        .flat_map(|mode| [unit(mode).0, data_dir_drop_in(mode)])
        .collect()
}
