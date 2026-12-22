//! `deploy/install.sh`, the node installer the Control Plane serves at
//! `GET /install.sh`: run under `dash` (or `sh`) against a fake release in a
//! temporary directory, staged with `DESTDIR` so nothing on the host changes
//! (no user, no `chown`, no enrollment, no `systemctl`: those are printed).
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
const VERSION: &str = env!("CARGO_PKG_VERSION");
const TARGET: &str = "x86_64-unknown-linux-musl";
const BINARY: &[u8] = b"#!/bin/sh\necho fake zefir-agent\n";
const TOKEN: &str = "zfe_do_not_print_me";
const CLI_BINARY: &[u8] = b"#!/bin/sh\necho \"zefir $* token=${ZEFIR_ENROLL_TOKEN:-unset}\"\n";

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
        fs::write(fixture.release().join(&asset), BINARY).unwrap();
        fixture.write_sums(&format!(
            "{}  zefir-agent-{VERSION}-other-target\n{}  {asset}\n",
            "0".repeat(64),
            sha256_hex(BINARY)
        ));
        fixture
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

    /// Adds the `zefir` and `zefir-control` binaries the interactive
    /// hand-over installs: a fake `zefir` that prints its arguments and
    /// whether it got the token.
    fn with_interactive_assets(&self) {
        let mut sums = fs::read_to_string(self.release().join("SHA256SUMS")).unwrap();
        for (name, binary) in [("zefir", CLI_BINARY), ("zefir-control", BINARY)] {
            let asset = format!("{name}-{VERSION}-{TARGET}");
            fs::write(self.release().join(&asset), binary).unwrap();
            let _ = writeln!(sums, "{}  {asset}", sha256_hex(binary));
        }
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
    f.write_sums(&format!("{}  {asset}\n", sha256_hex(upgraded)));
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

    // Without a token or flags it still hands over (the installer asks).
    let f = Fixture::new();
    f.with_interactive_assets();
    let output = f
        .command(&[])
        .env("ZEFIR_INTERACTIVE", "1")
        .env("ZEFIR_ENROLL_TOKEN", "")
        .output()
        .unwrap();
    assert!(output.status.success(), "{}", stderr(&output));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout).trim(),
        "zefir install token=unset"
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
    // The release has no `zefir`: nothing is installed.
    let f = Fixture::new();
    let output = f
        .command(&ENROLL)
        .env("ZEFIR_INTERACTIVE", "1")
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
    assert!(!f.staged("/usr/local/bin/zefir").exists());
    assert!(f.staged("/etc/systemd/system/zefir-agent.service").exists());

    let output = Fixture::new()
        .command(&[])
        .env("ZEFIR_INTERACTIVE", "maybe")
        .output()
        .unwrap();
    assert!(stderr(&output).contains("ZEFIR_INTERACTIVE must be auto, 0 or 1"));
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
        fs::write(
            &uname,
            format!("#!/bin/sh\nif [ \"$1\" = -m ]; then echo {machine}; else echo Linux; fi\n"),
        )
        .unwrap();
        fs::set_permissions(&uname, fs::Permissions::from_mode(0o755)).unwrap();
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
    f.write_sums(&format!("{}  {asset}\n", sha256_hex(BINARY)));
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
