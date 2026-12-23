//! `deploy/install.sh`, the installer published with every release and served
//! by the Control Plane at `GET /install.sh`: run under `dash` (or `sh`)
//! against a fake release in a temporary directory, staged with `DESTDIR` so
//! nothing on the host changes (no Docker installation, no user, no `chown`,
//! no enrollment, no `systemctl`: those are printed). The distribution comes
//! from a fake os-release file (`ZEFIR_OS_RELEASE`); Docker's absence from a
//! `PATH` made of the few tools the script needs.
#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fmt::Write as _;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use sha2::{Digest, Sha256};
use tempfile::TempDir;
use zefir_control::http::INSTALL_SCRIPT;

const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../deploy/install.sh");
const UNIT: &str = include_str!("../../../deploy/systemd/zefir-agent.service");
const UPDATER_PATH: &str = include_str!("../../../deploy/systemd/zefir-updater.path");
const UPDATER_SERVICE: &str = include_str!("../../../deploy/systemd/zefir-updater.service");
const VERSION: &str = env!("CARGO_PKG_VERSION");
const TARGET: &str = "x86_64-unknown-linux-musl";
const BINARY: &[u8] = b"#!/bin/sh\necho fake zefir-agent\n";
const TOKEN: &str = "zfe_do_not_print_me";
const CLI_BINARY: &[u8] = b"#!/bin/sh\necho \"zefir $* token=${ZEFIR_ENROLL_TOKEN:-unset}\"\n";
const UBUNTU: &str =
    "NAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nID=ubuntu\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\n";
/// The command a headless install without a domain prints.
const LATEST: &str = "https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh";

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut hex, byte| {
            let _ = write!(hex, "{byte:02x}");
            hex
        })
}

/// The POSIX shell the script runs under: `dash` when installed (it has no
/// bash extensions), otherwise `sh`.
fn shell() -> &'static str {
    let dash = Command::new("dash").arg("-c").arg("exit 0").status();
    if dash.is_ok_and(|status| status.success()) {
        "dash"
    } else {
        "sh"
    }
}

/// A fake release and a staging root.
struct Fixture {
    dir: TempDir,
}

impl Fixture {
    /// A release `v<VERSION>` with the agent for [`TARGET`] and its checksum.
    fn new() -> Self {
        let fixture = Self {
            dir: TempDir::new().unwrap(),
        };
        let asset = format!("zefir-agent-{VERSION}-{TARGET}");
        fs::create_dir_all(fixture.release()).unwrap();
        fs::create_dir_all(fixture.root()).unwrap();
        fixture.os_release(UBUNTU);
        fs::write(fixture.release().join(&asset), BINARY).unwrap();
        fixture.write_sums(&format!(
            "{}  zefir-agent-{VERSION}-other-target\n{}  {asset}\n{}",
            "0".repeat(64),
            sha256_hex(BINARY),
            fixture.cli_asset(TARGET)
        ));
        fixture
    }

    /// Publishes the `zefir` binary (the self-updater, installed in every
    /// mode) for `target`; returns its `SHA256SUMS` line.
    fn cli_asset(&self, target: &str) -> String {
        let asset = format!("zefir-{VERSION}-{target}");
        fs::write(self.release().join(&asset), CLI_BINARY).unwrap();
        format!("{}  {asset}\n", sha256_hex(CLI_BINARY))
    }

    /// Replaces the distribution's os-release file.
    fn os_release(&self, contents: &str) {
        fs::write(self.dir.path().join("os-release"), contents).unwrap();
    }

    /// A `PATH` with only the tools the script needs, and no `docker`.
    fn path_without_docker(&self) -> String {
        let bin = self.dir.path().join("no-docker-bin");
        fs::create_dir_all(&bin).unwrap();
        for tool in [
            "dash",
            "sh",
            "sed",
            "head",
            "tr",
            "mktemp",
            "rm",
            "cp",
            "awk",
            "cut",
            "sha256sum",
            "mkdir",
            "chmod",
            "mv",
            "dirname",
            "cat",
            "id",
            "grep",
            "uname",
        ] {
            let Some(found) = std::env::var("PATH")
                .unwrap()
                .split(':')
                .map(|dir| Path::new(dir).join(tool))
                .find(|p| p.is_file())
            else {
                continue;
            };
            let link = bin.join(tool);
            if !link.exists() {
                std::os::unix::fs::symlink(found, link).unwrap();
            }
        }
        bin.display().to_string()
    }

    fn release(&self) -> PathBuf {
        self.dir.path().join("releases").join(format!("v{VERSION}"))
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("root")
    }

    fn staged(&self, path: &str) -> PathBuf {
        self.root().join(path.trim_start_matches('/'))
    }

    /// Adds the `zefir-control` binary the interactive hand-over installs
    /// besides `zefir` (always published: a fake that prints its arguments
    /// and whether it got the token).
    fn with_interactive_assets(&self) {
        let mut sums = fs::read_to_string(self.release().join("SHA256SUMS")).unwrap();
        let asset = format!("zefir-control-{VERSION}-{TARGET}");
        fs::write(self.release().join(&asset), BINARY).unwrap();
        let _ = writeln!(sums, "{}  {asset}", sha256_hex(BINARY));
        self.write_sums(&sums);
    }

    fn write_sums(&self, sums: &str) {
        fs::write(self.release().join("SHA256SUMS"), sums).unwrap();
    }

    /// Runs the script staged under [`Self::root`] with `args`.
    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.shell();
        command.arg(SCRIPT).args(args);
        command
    }

    /// The shell with the fixture's environment, without the script.
    fn shell(&self) -> Command {
        let mut command = Command::new(shell());
        command
            .env_remove("ZEFIR_VERSION")
            .env_remove("ZEFIR_TARGET")
            .env_remove("ZEFIR_INTERACTIVE")
            .env_remove("ZEFIR_DOMAIN")
            .env_remove("ZEFIR_ACME_EMAIL")
            .env_remove("ZEFIR_INSTALL_DOCKER")
            .env("ZEFIR_OS_RELEASE", self.dir.path().join("os-release"))
            // No terminal unless a test gives one (`/dev/null` stands for it).
            .env("ZEFIR_TTY", self.dir.path().join("no-tty"))
            .env("DESTDIR", self.root())
            .env(
                "ZEFIR_RELEASE_URL",
                format!("file://{}/releases", self.dir.path().display()),
            )
            .env("ZEFIR_TARGET", TARGET)
            .env("ZEFIR_ENROLL_TOKEN", TOKEN);
        command
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

const ENROLL: [&str; 6] = [
    "--cp",
    "https://cp.example:8444",
    "--ca-sha256",
    "ab12",
    "--name",
    "edge-1",
];

#[test]
fn the_served_script_is_this_file_and_installs_this_version() {
    assert_eq!(INSTALL_SCRIPT, fs::read_to_string(SCRIPT).unwrap());
    // The Control Plane hands out the agent of its own version.
    assert!(
        INSTALL_SCRIPT.contains(&format!("\nDEFAULT_VERSION=\"{VERSION}\"\n")),
        "update DEFAULT_VERSION in deploy/install.sh to {VERSION}"
    );
}

#[test]
fn the_embedded_unit_is_the_shipped_hardened_unit() {
    let start = INSTALL_SCRIPT
        .find("cat >\"$tmp/zefir-agent.service\" <<'EOF'\n")
        .expect("the unit heredoc");
    let body = &INSTALL_SCRIPT[start..];
    let body = &body[body.find('\n').unwrap() + 1..];
    let embedded = &body[..=body.find("\nEOF\n").unwrap()];
    assert_eq!(
        embedded, UNIT,
        "deploy/install.sh must embed deploy/systemd/zefir-agent.service verbatim"
    );
    for line in [
        "User=zefir",
        "SupplementaryGroups=docker",
        "ExecStart=/usr/local/bin/zefir-agent run --config /etc/zefir/agent.toml",
        "NoNewPrivileges=yes",
        "ProtectSystem=strict",
        "ReadWritePaths=/var/lib/zefir /run/zefir",
        "CapabilityBoundingSet=",
    ] {
        assert!(UNIT.lines().any(|l| l == line), "missing {line}");
    }
}

/// The body of the heredoc that writes `file` in `deploy/install.sh`.
fn heredoc(file: &str) -> &'static str {
    let start = INSTALL_SCRIPT
        .find(&format!("cat >\"$tmp/{file}\" <<'EOF'\n"))
        .unwrap_or_else(|| panic!("the {file} heredoc"));
    let body = &INSTALL_SCRIPT[start..];
    let body = &body[body.find('\n').unwrap() + 1..];
    &body[..=body.find("\nEOF\n").unwrap()]
}

#[test]
fn the_embedded_updater_units_are_the_shipped_units() {
    assert_eq!(heredoc("zefir-updater.path"), UPDATER_PATH);
    assert_eq!(heredoc("zefir-updater.service"), UPDATER_SERVICE);
    assert!(UPDATER_PATH.contains("\nPathExists=/var/lib/zefir/update/request\n"));
    for line in [
        "Type=oneshot",
        "ExecStart=/usr/local/bin/zefir update apply-staged",
        "NoNewPrivileges=yes",
        "ProtectSystem=strict",
        "ReadWritePaths=/usr/local/bin -/var/lib/zefir-updater -/var/lib/zefir/update",
    ] {
        assert!(UPDATER_SERVICE.lines().any(|l| l == line), "missing {line}");
    }
}

#[test]
fn an_agent_install_sets_up_the_self_updater() {
    let f = Fixture::new();
    let output = f.run(&ENROLL);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    let cli = f.staged("/usr/local/bin/zefir");
    assert_eq!(fs::read(&cli).unwrap(), CLI_BINARY);
    assert_eq!(mode(&cli), 0o755);
    for (unit, contents) in [
        ("/etc/systemd/system/zefir-updater.path", UPDATER_PATH),
        ("/etc/systemd/system/zefir-updater.service", UPDATER_SERVICE),
    ] {
        assert_eq!(fs::read_to_string(f.staged(unit)).unwrap(), contents);
        assert_eq!(mode(&f.staged(unit)), 0o644);
    }
    assert_eq!(mode(&f.staged("/var/lib/zefir/update")), 0o770);
    let updater_dir = fs::metadata(f.staged("/var/lib/zefir-updater"))
        .unwrap()
        .permissions()
        .mode();
    assert_eq!(
        updater_dir & 0o7777,
        0o2750,
        "setgid: status.json is group zefir"
    );
    for expected in [
        "verified zefir-",
        "would run: chown root:zefir /var/lib/zefir/update",
        "would run: chown root:zefir /var/lib/zefir-updater",
        "would run: systemctl enable --now zefir-updater.path",
    ] {
        assert!(log.contains(expected), "missing {expected:?} in\n{log}");
    }
}

#[test]
fn a_staged_install_writes_the_files_and_only_prints_the_system_commands() {
    let f = Fixture::new();
    let output = f.run(&ENROLL);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");

    let binary = f.staged("/usr/local/bin/zefir-agent");
    assert_eq!(fs::read(&binary).unwrap(), BINARY);
    assert_eq!(mode(&binary), 0o755);
    let unit = f.staged("/etc/systemd/system/zefir-agent.service");
    assert_eq!(fs::read_to_string(&unit).unwrap(), UNIT);
    assert_eq!(mode(&unit), 0o644);
    let config = f.staged("/etc/zefir/agent.toml");
    assert_eq!(mode(&config), 0o640);
    assert_eq!(mode(&f.staged("/var/lib/zefir")), 0o750);
    let config = fs::read_to_string(&config).unwrap();
    assert!(
        config.contains("data_dir = \"/var/lib/zefir\"\n"),
        "{config}"
    );
    assert!(config.contains("node_name = \"edge-1\"\n"), "{config}");
    assert!(
        config.contains("[control_plane]\nurl = \"https://cp.example:8444\"\n"),
        "{config}"
    );

    for expected in [
        "would run: useradd --system",
        "would run: ZEFIR_ENROLL_TOKEN=<redacted> /usr/local/bin/zefir-agent enroll \
         --cp https://cp.example:8444 --ca-sha256 ab12 --config /etc/zefir/agent.toml --name edge-1",
        "would run: systemctl enable zefir-agent",
        "would run: systemctl restart zefir-agent",
    ] {
        assert!(log.contains(expected), "missing {expected:?} in\n{log}");
    }
    assert!(!log.contains(TOKEN), "the token leaked:\n{log}");
    assert_eq!(String::from_utf8_lossy(&output.stdout), "");
}

#[test]
fn re_running_keeps_the_configuration_and_skips_an_enrolled_node() {
    let f = Fixture::new();
    assert!(f.run(&ENROLL).status.success());
    let config = f.staged("/etc/zefir/agent.toml");
    fs::write(&config, "# edited by the operator\n").unwrap();
    fs::create_dir_all(f.staged("/var/lib/zefir/tls")).unwrap();
    fs::write(f.staged("/var/lib/zefir/tls/node.pem"), "certificate").unwrap();

    let output = f.run(&ENROLL);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert!(
        log.contains("/usr/local/bin/zefir-agent is up to date"),
        "{log}"
    );
    assert!(log.contains("already enrolled"), "{log}");
    assert!(!log.contains("enroll --cp"), "{log}");
    assert!(
        log.contains("would run: systemctl start zefir-agent"),
        "{log}"
    );
    assert_eq!(
        fs::read_to_string(&config).unwrap(),
        "# edited by the operator\n"
    );

    // --force enrolls again.
    let mut args = ENROLL.to_vec();
    args.push("--force");
    let log = stderr(&f.run(&args));
    assert!(log.contains("--name edge-1 --force"), "{log}");
}

#[test]
fn a_new_release_replaces_the_binary_and_restarts_the_service() {
    let f = Fixture::new();
    fs::create_dir_all(f.staged("/var/lib/zefir/tls")).unwrap();
    fs::write(f.staged("/var/lib/zefir/tls/node.pem"), "certificate").unwrap();
    assert!(f.run(&[]).status.success());

    let upgraded = b"#!/bin/sh\necho upgraded\n";
    let asset = format!("zefir-agent-{VERSION}-{TARGET}");
    fs::write(f.release().join(&asset), upgraded).unwrap();
    f.write_sums(&format!(
        "{}  {asset}\n{}",
        sha256_hex(upgraded),
        f.cli_asset(TARGET)
    ));
    let output = f.run(&[]);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert_eq!(
        fs::read(f.staged("/usr/local/bin/zefir-agent")).unwrap(),
        upgraded
    );
    assert!(
        log.contains("would run: systemctl restart zefir-agent"),
        "{log}"
    );
}

#[test]
fn a_bad_or_missing_checksum_installs_nothing() {
    let asset = format!("zefir-agent-{VERSION}-{TARGET}");
    for (sums, error) in [
        (
            format!("{}  {asset}\n", "1".repeat(64)),
            "checksum mismatch",
        ),
        (
            format!("{}  other-asset\n", sha256_hex(BINARY)),
            "no valid checksum",
        ),
        (format!("{}  {asset}\n", "zz"), "no valid checksum"),
    ] {
        let f = Fixture::new();
        f.write_sums(&sums);
        let output = f.run(&ENROLL);
        let log = stderr(&output);
        assert!(!output.status.success(), "{log}");
        assert!(log.contains(error), "{error}: {log}");
        assert_eq!(fs::read_dir(f.root()).unwrap().count(), 0, "{log}");
    }
}

#[test]
fn a_dry_run_verifies_the_download_and_changes_nothing() {
    let f = Fixture::new();
    let mut args = ENROLL.to_vec();
    args.push("--dry-run");
    let output = f.run(&args);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert!(log.contains("verified zefir-agent-"), "{log}");
    assert!(
        log.contains("would install /usr/local/bin/zefir-agent"),
        "{log}"
    );
    assert!(log.contains("would write /etc/zefir/agent.toml"), "{log}");
    assert_eq!(fs::read_dir(f.root()).unwrap().count(), 0, "{log}");
}

#[test]
fn without_a_control_plane_the_agent_is_installed_but_not_started() {
    let f = Fixture::new();
    let output = f.run(&[]);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert!(f.staged("/usr/local/bin/zefir-agent").exists());
    assert!(!f.staged("/etc/zefir/agent.toml").exists());
    assert!(log.contains("not enrolled"), "{log}");
    assert!(!log.contains("would run: systemctl"), "{log}");
}

#[test]
fn invalid_input_is_refused_before_anything_changes() {
    /// Arguments, extra environment, expected error.
    type Case = (
        &'static [&'static str],
        &'static [(&'static str, &'static str)],
        &'static str,
    );
    let cases: [Case; 7] = [
        (
            &["--cp", "http://cp.example:8444"],
            &[],
            "--cp must be https://",
        ),
        (&["--cp", "https://cp\"x"], &[], "unexpected characters"),
        (&["--name", "Edge_1"], &[], "--name must use"),
        (&["--bogus"], &[], "unknown argument: --bogus"),
        (&["--version"], &[], "--version needs a value"),
        (
            &[],
            &[("ZEFIR_RELEASE_URL", "http://mirror.example")],
            "only https://",
        ),
        (
            &["--cp", "https://cp.example:8444", "--ca-sha256", "ab12"],
            &[("ZEFIR_ENROLL_TOKEN", "")],
            "token is missing",
        ),
    ];
    for (args, env, error) in cases {
        let f = Fixture::new();
        let mut command = f.command(args);
        for (key, value) in env {
            command.env(key, value);
        }
        let output = command.output().unwrap();
        let log = stderr(&output);
        assert!(!output.status.success(), "{args:?}: {log}");
        assert!(log.contains(error), "{args:?}: expected {error:?} in {log}");
        assert_eq!(fs::read_dir(f.root()).unwrap().count(), 0, "{log}");
    }
}

#[test]
fn a_terminal_hands_over_to_the_interactive_installer() {
    let f = Fixture::new();
    f.with_interactive_assets();
    let output = f
        .command(&ENROLL)
        .env("ZEFIR_INTERACTIVE", "1")
        .env("ZEFIR_TTY", "/dev/null")
        .output()
        .unwrap();
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    for binary in ["zefir-agent", "zefir", "zefir-control"] {
        let path = f.staged(&format!("/usr/local/bin/{binary}"));
        assert_eq!(mode(&path), 0o755, "{binary}: {log}");
    }
    // The staged `zefir` ran with the flags; the token went through the
    // environment only.
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.trim(),
        format!(
            "zefir install --mode agent --cp https://cp.example:8444 --ca-sha256 ab12 --name edge-1 token={TOKEN}"
        )
    );
    assert!(!log.contains(TOKEN), "{log}");
    assert!(log.contains("starting the interactive installer"), "{log}");
    // Nothing else was installed: `zefir install` does the rest.
    assert!(!f.staged("/etc/systemd/system/zefir-agent.service").exists());
    assert!(!f.staged("/etc/zefir").exists());

    // Without a token or flags it hands over in all-in-one mode (the
    // installer asks for the domain).
    let f = Fixture::new();
    f.with_interactive_assets();
    let output = f
        .command(&[])
        .env("ZEFIR_INTERACTIVE", "1")
        .env("ZEFIR_ENROLL_TOKEN", "")
        .env("ZEFIR_TTY", "/dev/null")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "zefir install --mode all-in-one token=unset"
    );

    // A dry run only says what it would run.
    let f = Fixture::new();
    f.with_interactive_assets();
    let output = f
        .command(&["--dry-run"])
        .env("ZEFIR_INTERACTIVE", "1")
        .output()
        .unwrap();
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert!(
        log.contains("would run: /usr/local/bin/zefir install"),
        "{log}"
    );
    assert_eq!(fs::read_dir(f.root()).unwrap().count(), 0, "{log}");
}

#[test]
fn the_hand_over_verifies_every_binary_first() {
    // The release has no `zefir-control`: nothing is installed.
    let f = Fixture::new();
    let output = f
        .command(&ENROLL)
        .env("ZEFIR_INTERACTIVE", "1")
        .env("ZEFIR_TTY", "/dev/null")
        .output()
        .unwrap();
    let log = stderr(&output);
    assert!(!output.status.success(), "{log}");
    assert!(log.contains("cannot download"), "{log}");
    assert_eq!(fs::read_dir(f.root()).unwrap().count(), 0, "{log}");

    // Piped (no terminal), the non-interactive path runs as before.
    let f = Fixture::new();
    f.with_interactive_assets();
    let output = f.run(&ENROLL);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(!f.staged("/usr/local/bin/zefir-control").exists());
    assert!(
        f.staged("/usr/local/bin/zefir").exists(),
        "the self-updater is installed"
    );
    assert!(f.staged("/etc/systemd/system/zefir-agent.service").exists());

    let output = Fixture::new()
        .command(&[])
        .env("ZEFIR_INTERACTIVE", "maybe")
        .output()
        .unwrap();
    assert!(stderr(&output).contains("ZEFIR_INTERACTIVE must be auto, 0 or 1"));

    // Forced without any terminal, the hand-over fails before installing.
    let f = Fixture::new();
    f.with_interactive_assets();
    let output = f
        .command(&[])
        .env("ZEFIR_INTERACTIVE", "1")
        .env("ZEFIR_ENROLL_TOKEN", "")
        .output()
        .unwrap();
    let log = stderr(&output);
    assert!(!output.status.success(), "{log}");
    assert!(
        log.contains("no terminal for the interactive installer: pass --domain"),
        "{log}"
    );
    assert_eq!(fs::read_dir(f.root()).unwrap().count(), 0, "{log}");
}

#[test]
fn the_architecture_is_detected_from_uname() {
    let f = Fixture::new();
    let bin = f.dir.path().join("bin");
    fs::create_dir_all(&bin).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    // Always the static (musl) build, also on this glibc host.
    for (machine, expected) in [
        ("aarch64", Some("aarch64-unknown-linux-musl")),
        ("arm64", Some("aarch64-unknown-linux-musl")),
        ("x86_64", Some("x86_64-unknown-linux-musl")),
        ("amd64", Some("x86_64-unknown-linux-musl")),
        ("riscv64", None),
    ] {
        let uname = bin.join("uname");
        write_executable(
            &uname,
            &format!("#!/bin/sh\nif [ \"$1\" = -m ]; then echo {machine}; else echo Linux; fi\n"),
        );
        let output = f
            .command(&["--dry-run"])
            .env_remove("ZEFIR_TARGET")
            .env("PATH", &path)
            .output()
            .unwrap();
        let log = stderr(&output);
        // The fake release only has the x86_64 musl asset: the download of
        // any other target fails after the target was chosen.
        if let Some(target) = expected {
            assert!(
                log.contains(&format!("downloading zefir-agent-{VERSION}-{target} ")),
                "{machine}: {log}"
            );
            assert_eq!(output.status.success(), target == TARGET, "{log}");
        } else {
            assert!(!output.status.success());
            assert!(log.contains("unsupported architecture: riscv64"), "{log}");
        }
    }
}

#[test]
fn zefir_target_overrides_the_detected_target() {
    let f = Fixture::new();
    let target = "x86_64-unknown-linux-gnu";
    let asset = format!("zefir-agent-{VERSION}-{target}");
    fs::write(f.release().join(&asset), BINARY).unwrap();
    f.write_sums(&format!(
        "{}  {asset}\n{}",
        sha256_hex(BINARY),
        f.cli_asset(target)
    ));
    let output = f
        .command(&["--dry-run"])
        .env("ZEFIR_TARGET", target)
        .output()
        .unwrap();
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert!(log.contains(&format!("verified {asset} ")), "{log}");

    let output = f
        .command(&["--dry-run"])
        .env("ZEFIR_TARGET", "x86_64;rm")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(stderr(&output).contains("invalid ZEFIR_TARGET"));
}

#[test]
fn a_truncated_download_runs_nothing() {
    let script = fs::read(SCRIPT).unwrap();
    // Piped whole, the script runs (the control case).
    let piped = |bytes: &[u8], f: &Fixture| {
        let mut child = f
            .shell()
            .args(["-s", "--", "--dry-run"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), bytes).unwrap();
        child.wait_with_output().unwrap()
    };
    let f = Fixture::new();
    let output = piped(&script, &f);
    assert!(output.status.success(), "{}", stderr(&output));
    assert!(stderr(&output).contains("downloading"));

    // Cut anywhere before the last line, it does nothing at all.
    let last_line = script[..script.len() - 1]
        .iter()
        .rposition(|&b| b == b'\n')
        .unwrap();
    for cut in (1..8)
        .map(|eighth| script.len() * eighth / 8)
        .chain([last_line])
    {
        let f = Fixture::new();
        let output = piped(&script[..cut], &f);
        let log = stderr(&output);
        assert!(!log.contains("downloading"), "cut at {cut}: {log}");
        assert!(!log.contains("would "), "cut at {cut}: {log}");
        assert_eq!(fs::read_dir(f.root()).unwrap().count(), 0, "cut at {cut}");
    }
}

/// Runs the fixture's script without an enrollment token (all-in-one by
/// default) and with the hand-over binaries.
fn all_in_one(f: &Fixture, args: &[&str], env: &[(&str, &str)]) -> Output {
    f.with_interactive_assets();
    let mut command = f.command(args);
    command.env("ZEFIR_ENROLL_TOKEN", "");
    for (key, value) in env {
        command.env(key, value);
    }
    command.output().unwrap()
}

#[test]
fn piped_without_a_domain_or_a_terminal_fails_with_the_command_to_run() {
    let f = Fixture::new();
    let output = all_in_one(&f, &[], &[]);
    let log = stderr(&output);
    assert!(!output.status.success(), "{log}");
    for expected in [
        "error: the domain is missing",
        &format!("curl -fsSL {LATEST} \\"),
        "| sudo sh -s -- --domain zefir.example.com --acme-email you@example.com",
        "sudo ZEFIR_DOMAIN=zefir.example.com sh",
        "--no-domain",
    ] {
        assert!(log.contains(expected), "missing {expected:?} in\n{log}");
    }
    // Nothing was downloaded or installed.
    assert!(!log.contains("downloading"), "{log}");
    assert_eq!(fs::read_dir(f.root()).unwrap().count(), 0, "{log}");
}

#[test]
fn a_domain_hands_over_to_the_unattended_all_in_one_installer() {
    let expected = "zefir install --mode all-in-one --domain cp.example.com \
                    --acme-email ops@example.com --skip-dns-check --migrate all --yes token=unset";
    let f = Fixture::new();
    let output = all_in_one(
        &f,
        &[
            "--domain",
            "cp.example.com",
            "--acme-email",
            "ops@example.com",
            "--skip-dns-check",
            "--migrate",
            "all",
        ],
        &[],
    );
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);
    assert!(
        log.contains("running: /usr/local/bin/zefir install --mode all-in-one"),
        "{log}"
    );
    for binary in ["zefir-agent", "zefir", "zefir-control"] {
        let path = f.staged(&format!("/usr/local/bin/{binary}"));
        assert_eq!(mode(&path), 0o755, "{binary}: {log}");
    }
    // `zefir install` writes the units and the configuration.
    assert!(!f.staged("/etc/zefir").exists());

    // The environment variables are the same as the flags.
    let f = Fixture::new();
    let output = all_in_one(
        &f,
        &["--skip-dns-check", "--migrate=all"],
        &[
            ("ZEFIR_DOMAIN", "cp.example.com"),
            ("ZEFIR_ACME_EMAIL", "ops@example.com"),
        ],
    );
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(String::from_utf8_lossy(&output.stdout).trim(), expected);

    // --no-domain is explicit; an enrollment token is not passed on.
    let f = Fixture::new();
    f.with_interactive_assets();
    let output = f
        .command(&["--mode", "all-in-one", "--no-domain"])
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "zefir install --mode all-in-one --no-domain --yes token=unset"
    );

    // A dry run says what it would run.
    let f = Fixture::new();
    let output = all_in_one(&f, &["--domain", "cp.example.com", "--dry-run"], &[]);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert!(
        log.contains("would run: /usr/local/bin/zefir install --mode all-in-one --domain cp.example.com --yes"),
        "{log}"
    );
    assert_eq!(fs::read_dir(f.root()).unwrap().count(), 0, "{log}");
}

#[test]
fn a_control_plane_or_a_token_keeps_the_agent_mode() {
    // The command a Control Plane prints: the token and --cp.
    let f = Fixture::new();
    f.with_interactive_assets();
    let output = f.run(&ENROLL);
    let log = stderr(&output);
    assert!(output.status.success(), "{log}");
    assert!(
        log.contains("would run: systemctl restart zefir-agent"),
        "{log}"
    );
    assert!(!f.staged("/usr/local/bin/zefir-control").exists(), "{log}");
    assert!(f.staged("/usr/local/bin/zefir").exists(), "{log}");

    // --cp alone (the token missing) is still an agent install.
    let output = all_in_one(
        &Fixture::new(),
        &["--cp", "https://cp.example:8444", "--ca-sha256", "ab12"],
        &[],
    );
    assert!(
        stderr(&output).contains("token is missing"),
        "{}",
        stderr(&output)
    );

    let output = Fixture::new()
        .command(&["--mode", "all-in-one", "--cp", "https://cp.example:8444"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(stderr(&output).contains("--cp is for --mode agent"));
}

#[test]
fn invalid_all_in_one_input_is_refused_before_anything_changes() {
    for (args, env, error) in [
        (
            &["--mode", "both"][..],
            &[][..],
            "--mode must be all-in-one or agent",
        ),
        (
            &["--domain", "cp example"],
            &[],
            "--domain must be a host name",
        ),
        (
            &["--domain", "cp.example.com", "--no-domain"],
            &[],
            "not both",
        ),
        (
            &["--acme-email", "o\"ps@x.com", "--no-domain"],
            &[],
            "--acme-email contains",
        ),
        (
            &["--migrate", "a;b", "--no-domain"],
            &[],
            "--migrate must be",
        ),
        (&["--domain"], &[], "--domain needs a value"),
        (
            &["--no-domain"],
            &[("ZEFIR_INSTALL_DOCKER", "maybe")],
            "ZEFIR_INSTALL_DOCKER must be",
        ),
    ] {
        let f = Fixture::new();
        let output = all_in_one(&f, args, env);
        let log = stderr(&output);
        assert!(!output.status.success(), "{args:?}: {log}");
        assert!(log.contains(error), "{args:?}: expected {error:?} in {log}");
        assert_eq!(fs::read_dir(f.root()).unwrap().count(), 0, "{log}");
    }
}

#[test]
fn the_distribution_is_identified_and_others_are_warned() {
    for (os_release, expected) in [
        (UBUNTU, "Ubuntu 24.04.1 LTS: supported"),
        (
            "ID=debian\nVERSION_ID=\"12\"\nPRETTY_NAME=\"Debian GNU/Linux 12 (bookworm)\"\n",
            "Debian GNU/Linux 12 (bookworm): supported",
        ),
        (
            "ID=\"rocky\"\nVERSION_ID=\"9.4\"\nPRETTY_NAME=\"Rocky Linux 9.4 (Blue Onyx)\"\n",
            "Rocky Linux 9.4 (Blue Onyx): supported on a best-effort basis (tier 2)",
        ),
        (
            "ID=ubuntu\nVERSION_ID=\"20.04\"\nPRETTY_NAME=\"Ubuntu 20.04.6 LTS\"\n",
            "warning: Ubuntu 20.04.6 LTS is not a tested distribution",
        ),
        ("ID=arch\n", "warning: arch is not a tested distribution"),
    ] {
        let f = Fixture::new();
        f.os_release(os_release);
        let output = all_in_one(&f, &["--no-domain"], &[]);
        let log = stderr(&output);
        // A warning never stops the installation.
        assert!(output.status.success(), "{log}");
        assert!(log.contains(expected), "expected {expected:?} in {log}");
    }
    let f = Fixture::new();
    fs::remove_file(f.dir.path().join("os-release")).unwrap();
    let output = all_in_one(&f, &["--no-domain"], &[]);
    assert!(output.status.success());
    assert!(stderr(&output).contains("warning: cannot identify the distribution"));
}

#[test]
fn a_missing_docker_is_installed_unless_refused() {
    let rocky = "ID=\"rocky\"\nVERSION_ID=\"9.4\"\nPRETTY_NAME=\"Rocky Linux 9.4\"\n";
    for (os_release, expected) in [
        (
            UBUNTU,
            &["would run: sh get-docker.sh (downloaded from https://get.docker.com)"][..],
        ),
        (
            rocky,
            &[
                "would run: dnf config-manager --add-repo https://download.docker.com/linux/centos/docker-ce.repo",
                "would run: dnf -y install docker-ce docker-ce-cli containerd.io",
            ],
        ),
    ] {
        let f = Fixture::new();
        f.os_release(os_release);
        let path = f.path_without_docker();
        let output = all_in_one(&f, &["--no-domain"], &[("PATH", &path)]);
        let log = stderr(&output);
        assert!(output.status.success(), "{log}");
        assert!(
            log.contains("Docker is not installed: installing it"),
            "{log}"
        );
        for line in expected {
            assert!(log.contains(line), "missing {line:?} in\n{log}");
        }
        assert!(
            log.contains("would run: systemctl enable --now docker"),
            "{log}"
        );
        // Docker comes before the download.
        assert!(
            log.find("Docker is not installed") < log.find("downloading"),
            "{log}"
        );
    }

    // Refused, or not installable here: nothing is downloaded.
    for (args, os_release, error) in [
        (
            &["--no-domain", "--no-install-docker"][..],
            UBUNTU,
            "Docker is not installed: install it",
        ),
        (
            &["--no-domain"],
            "ID=gentoo\n",
            "cannot be installed automatically on gentoo",
        ),
    ] {
        let f = Fixture::new();
        f.os_release(os_release);
        let path = f.path_without_docker();
        let output = all_in_one(&f, args, &[("PATH", &path)]);
        let log = stderr(&output);
        assert!(!output.status.success(), "{log}");
        assert!(log.contains(error), "{args:?}: expected {error:?} in {log}");
        assert!(!log.contains("downloading"), "{log}");
        assert_eq!(fs::read_dir(f.root()).unwrap().count(), 0, "{log}");
    }
    let f = Fixture::new();
    let output = all_in_one(
        &f,
        &["--no-domain"],
        &[
            ("PATH", &f.path_without_docker()),
            ("ZEFIR_INSTALL_DOCKER", "0"),
        ],
    );
    assert!(stderr(&output).contains("Docker is not installed: install it"));
}

/// Writes `contents` to `path` as an executable (mode 0755) that can be run
/// right away. A `cp` child process writes it, so this process never holds it
/// open for writing: a `fork` in another test thread would inherit that
/// descriptor until its `exec`, and running the script then fails with
/// `ETXTBSY` ("Text file busy").
fn write_executable(path: &Path, contents: &str) {
    let mut staging = path.as_os_str().to_owned();
    staging.push(".staging");
    fs::write(&staging, contents).unwrap();
    let status = Command::new("cp").arg(&staging).arg(path).status().unwrap();
    assert!(status.success(), "cp {} failed", path.display());
    fs::remove_file(&staging).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
}
