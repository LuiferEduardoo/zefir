//! `zefir update apply-staged`: the privileged side of the self-update, run as
//! root by `zefir-updater.service` when `zefir-updater.path` sees a request
//! file (see `docs/updates.md`).
//!
//! The unprivileged `zefir-control`/`zefir-agent` services can only write the
//! request file, which holds a version and nothing else. This side:
//!
//! 1. reads it without following symlinks, deletes it, and accepts only a
//!    strict `MAJOR.MINOR.PATCH` newer than its own version
//!    ([`zefir_domain::update::parse_request`]);
//! 2. downloads `SHA256SUMS` and the binaries installed in the binary
//!    directory itself, over HTTPS, into a root-only staging directory,
//!    verifies every checksum and that each binary prints
//!    `<name> <version>` for `--version`;
//! 3. installs each binary atomically, keeping the old one as
//!    `<name>.previous`;
//! 4. restarts the services that were running, waits for them to be healthy,
//!    and restores the `.previous` binaries if they are not;
//! 5. records every phase in `status.json` ([`zefir_domain::update::UpdateRun`])
//!    for the Control Plane to report.
//!
//! The host (systemd, the health probe, the clock) is behind [`UpdateHost`]
//! so the whole sequence is tested with temporary directories and fakes.

#[cfg(test)]
mod tests;

use std::ffi::OsStr;
use std::io::{Read as _, Write};
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use zefir_adapters::update::{BINARIES, ReleaseDownloader, encode_run};
use zefir_domain::Timestamp;
use zefir_domain::update::{MAX_REQUEST_BYTES, UpdatePhase, UpdateRun, Version, parse_request};

/// The request file the services write (`/var/lib/zefir` is writable by both
/// units whatever `data_dir` says).
pub const REQUEST_FILE: &str = "/var/lib/zefir/update/request";
/// The updater's own directory (`2750 root:zefir`): `status.json` and the
/// root-only staging directory.
pub const STATE_DIR: &str = "/var/lib/zefir-updater";
/// Where the binaries live.
pub const BIN_DIR: &str = "/usr/local/bin";
/// The Control Plane's configuration, read for its health URL.
pub const CONTROL_CONFIG: &str = "/etc/zefir/zefir.toml";
/// The status file, under [`STATE_DIR`].
pub const STATUS_FILE: &str = "status.json";
/// The units restarted when they run, in this order.
pub const UNITS: [&str; 2] = ["zefir-control", "zefir-agent"];

/// The state of a systemd unit, as far as health is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnitState {
    /// `ActiveState` is `active` (or `activating`/`reloading`).
    pub active: bool,
    /// `NRestarts`: automatic restarts (`Restart=on-failure`).
    pub restarts: u64,
}

/// What the updater needs from the host besides files.
#[async_trait]
pub trait UpdateHost: Send + Sync {
    /// The state of `unit`.
    async fn unit_state(&self, unit: &str) -> Result<UnitState, String>;
    /// Restarts `unit` (waits for systemd to finish the job).
    async fn restart(&self, unit: &str) -> Result<(), String>;
    /// Whether `url` answers `200`.
    async fn http_ok(&self, url: &str) -> bool;
    /// The current time.
    fn now(&self) -> Timestamp;
    /// Waits for `duration`.
    async fn sleep(&self, duration: Duration);
}

/// The real host: `systemctl`, `reqwest`, the system clock.
#[derive(Debug, Clone)]
pub struct SystemHost {
    systemctl: PathBuf,
    client: reqwest::Client,
}

impl SystemHost {
    /// Runs `systemctl` from `PATH`.
    ///
    /// # Errors
    ///
    /// The HTTP client cannot be built.
    pub fn new() -> Result<Self, String> {
        Self::with_systemctl(PathBuf::from("systemctl"))
    }

    /// Runs the given `systemctl` (tests).
    ///
    /// # Errors
    ///
    /// The HTTP client cannot be built.
    pub fn with_systemctl(systemctl: PathBuf) -> Result<Self, String> {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self { systemctl, client })
    }

    async fn systemctl(&self, args: &[&str]) -> Result<String, String> {
        let output = tokio::process::Command::new(&self.systemctl)
            .args(args)
            .output()
            .await
            .map_err(|e| format!("cannot run systemctl: {e}"))?;
        if !output.status.success() {
            return Err(format!(
                "systemctl {} failed: {}",
                args.join(" "),
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Parses `systemctl show --property=ActiveState,NRestarts` output.
#[must_use]
pub fn parse_unit_state(output: &str) -> UnitState {
    let mut state = UnitState {
        active: false,
        restarts: 0,
    };
    for line in output.lines() {
        match line.split_once('=') {
            Some(("ActiveState", value)) => {
                state.active = matches!(value.trim(), "active" | "activating" | "reloading");
            }
            Some(("NRestarts", value)) => state.restarts = value.trim().parse().unwrap_or(0),
            _ => {}
        }
    }
    state
}

#[async_trait]
impl UpdateHost for SystemHost {
    async fn unit_state(&self, unit: &str) -> Result<UnitState, String> {
        let output = self
            .systemctl(&["show", "--property=ActiveState,NRestarts", unit])
            .await?;
        Ok(parse_unit_state(&output))
    }

    async fn restart(&self, unit: &str) -> Result<(), String> {
        self.systemctl(&["restart", unit]).await.map(drop)
    }

    async fn http_ok(&self, url: &str) -> bool {
        self.client
            .get(url)
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }

    fn now(&self) -> Timestamp {
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX));
        Timestamp::from_millis(millis)
    }

    async fn sleep(&self, duration: Duration) {
        tokio::time::sleep(duration).await;
    }
}

/// Where the updater reads and writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdaterPaths {
    /// The request file.
    pub request: PathBuf,
    /// `status.json` and `staging/`.
    pub state_dir: PathBuf,
    /// The installed binaries.
    pub bin_dir: PathBuf,
    /// The Control Plane's configuration (health URL).
    pub control_config: PathBuf,
}

impl Default for UpdaterPaths {
    fn default() -> Self {
        Self {
            request: PathBuf::from(REQUEST_FILE),
            state_dir: PathBuf::from(STATE_DIR),
            bin_dir: PathBuf::from(BIN_DIR),
            control_config: PathBuf::from(CONTROL_CONFIG),
        }
    }
}

/// How long health may take.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HealthTimings {
    /// The services must be active (and the Control Plane answer) within this.
    pub timeout: Duration,
    /// Then they must stay active, without automatic restarts, for this long.
    pub settle: Duration,
    /// Between two probes.
    pub interval: Duration,
}

impl Default for HealthTimings {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(120),
            settle: Duration::from_secs(15),
            interval: Duration::from_secs(2),
        }
    }
}

/// The health URL of the Control Plane from its configuration: its plain-HTTP
/// `listen` on the loopback interface (what `zefir install` writes), probed
/// at `/healthz`. `None` when it serves HTTPS or the file is missing or
/// unreadable: unit state only then.
#[must_use]
pub fn control_health_url(config: &str) -> Option<String> {
    let value: toml::Table = config.parse().ok()?;
    if value.contains_key("tls") {
        return None;
    }
    let listen: SocketAddr = value
        .get("listen")
        .and_then(toml::Value::as_str)
        .unwrap_or("127.0.0.1:8443")
        .parse()
        .ok()?;
    let ip = listen.ip();
    if !(ip.is_loopback() || ip.is_unspecified()) {
        return None;
    }
    let host = if ip.is_ipv6() { "[::1]" } else { "127.0.0.1" };
    Some(format!("http://{host}:{}/healthz", listen.port()))
}

/// The updater.
pub struct Updater<'a> {
    /// Where it works.
    pub paths: UpdaterPaths,
    /// The host.
    pub host: &'a dyn UpdateHost,
    /// Where releases come from.
    pub downloader: ReleaseDownloader,
    /// This host's release target.
    pub target: String,
    /// The version installed now (its own).
    pub current: Version,
    /// Health timings.
    pub timings: HealthTimings,
    /// Progress lines (the journal).
    pub log: &'a mut dyn Write,
}

/// Why reading the request failed.
#[derive(Debug)]
enum RequestError {
    /// There is no request: nothing to do.
    Missing,
    /// There is one, but it is not acceptable.
    Invalid(String),
}

/// Reads and deletes the request file. Its directory and the file itself
/// are opened without following symlinks (the `zefir` user owns
/// `/var/lib/zefir` and could swap either for a link), a non-regular file or
/// more than [`MAX_REQUEST_BYTES`] bytes are refused, and the file is
/// deleted in every case so the path unit does not trigger again.
fn take_request(path: &Path) -> Result<Version, RequestError> {
    use rustix::fs::{AtFlags, Mode, OFlags};
    let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
        return Err(RequestError::Invalid(
            "the request path has no file name".to_owned(),
        ));
    };
    let dir = if dir.as_os_str().is_empty() {
        Path::new(".")
    } else {
        dir
    };
    let dir = match rustix::fs::open(
        dir,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(dir) => dir,
        Err(rustix::io::Errno::NOENT) => return Err(RequestError::Missing),
        Err(err) => {
            return Err(RequestError::Invalid(format!(
                "cannot open the request directory (a symlink is refused): {err}"
            )));
        }
    };
    // `NOFOLLOW`: a symlink is refused; `NONBLOCK`: a FIFO cannot hang us.
    let opened = rustix::fs::openat(
        &dir,
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    );
    let result = match opened {
        Err(rustix::io::Errno::NOENT) => return Err(RequestError::Missing),
        Err(err) => Err(RequestError::Invalid(format!(
            "cannot open the request (a symlink is refused): {err}"
        ))),
        Ok(fd) => read_request(std::fs::File::from(fd)),
    };
    // Unlinks the entry itself (a symlink, never its target); a directory
    // planted there is removed if empty.
    let removed = rustix::fs::unlinkat(&dir, name, AtFlags::empty()).or_else(|err| {
        if err == rustix::io::Errno::ISDIR || err == rustix::io::Errno::PERM {
            rustix::fs::unlinkat(&dir, name, AtFlags::REMOVEDIR)
        } else {
            Err(err)
        }
    });
    if let Err(err) = removed
        && err != rustix::io::Errno::NOENT
    {
        return Err(RequestError::Invalid(format!(
            "cannot delete the request: {err}"
        )));
    }
    result
}

fn read_request(file: std::fs::File) -> Result<Version, RequestError> {
    let invalid =
        |e: std::io::Error| RequestError::Invalid(format!("cannot read the request: {e}"));
    if !file.metadata().map_err(invalid)?.is_file() {
        return Err(RequestError::Invalid(
            "the request is not a regular file".to_owned(),
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_REQUEST_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(invalid)?;
    parse_request(&bytes).map_err(|e| RequestError::Invalid(e.to_string()))
}

/// Writes `bytes` to `path` atomically: a temporary file next to it,
/// `fsync`, `mode`, `rename`, then `fsync` of the directory.
fn write_atomic(path: &Path, bytes: &[u8], mode: u32) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path.file_name().unwrap_or_else(|| OsStr::new("file"));
    let mut temp_name = std::ffi::OsString::from(".");
    temp_name.push(name);
    temp_name.push(".zefir-new");
    let temp = dir.join(temp_name);
    let _ = std::fs::remove_file(&temp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&temp)?;
    file.write_all(bytes)?;
    file.set_permissions(std::fs::Permissions::from_mode(mode))?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&temp, path)?;
    std::fs::File::open(dir)?.sync_all()
}

/// `<name>.previous` next to `binary`.
fn previous_of(binary: &Path) -> PathBuf {
    let mut name = binary.as_os_str().to_owned();
    name.push(".previous");
    PathBuf::from(name)
}

/// Runs `binary --version`, retrying while the file is still busy being
/// written by another process (`ETXTBSY`).
async fn version_output(binary: &Path) -> Result<String, String> {
    const ETXTBSY: i32 = 26;
    let mut attempts = 0;
    loop {
        let run = tokio::process::Command::new(binary)
            .arg("--version")
            .kill_on_drop(true)
            .output();
        match tokio::time::timeout(Duration::from_secs(10), run).await {
            Err(_) => return Err("--version did not answer within 10 s".to_owned()),
            Ok(Err(err)) if err.raw_os_error() == Some(ETXTBSY) && attempts < 20 => {
                attempts += 1;
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Ok(Err(err)) => return Err(format!("cannot run it: {err}")),
            Ok(Ok(output)) => {
                return Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned());
            }
        }
    }
}

impl Updater<'_> {
    fn status_path(&self) -> PathBuf {
        self.paths.state_dir.join(STATUS_FILE)
    }

    fn staging(&self) -> PathBuf {
        self.paths.state_dir.join("staging")
    }

    fn say(&mut self, line: impl AsRef<str>) {
        // The journal is best effort: a broken stderr must not stop an update.
        let _ = writeln!(self.log, "zefir-updater: {}", line.as_ref());
    }

    /// Writes the run to `status.json` (best effort, logged).
    fn record(&mut self, run: &UpdateRun) {
        if let Err(err) = write_atomic(&self.status_path(), encode_run(run).as_bytes(), 0o640) {
            self.say(format!("cannot write the status file: {err}"));
        }
    }

    fn advance(&mut self, run: &mut UpdateRun, phase: UpdatePhase) {
        if run.advance(phase, self.host.now()).is_ok() {
            self.say(format!("{phase}"));
            self.record(run);
        }
    }

    fn fail(&mut self, run: &mut UpdateRun, error: impl Into<String>) {
        let error = error.into();
        self.say(format!("error: {error}"));
        run.fail(error, self.host.now());
        self.record(run);
    }

    /// Runs one update. Returns `None` when there was no request (the path
    /// unit can trigger spuriously), otherwise the finished run.
    pub async fn run(&mut self) -> Option<UpdateRun> {
        let request = take_request(&self.paths.request);
        let id = format!("{}-{}", self.host.now().as_millis(), std::process::id());
        let (to, refused) = match request {
            Err(RequestError::Missing) => return None,
            Ok(version) => (Some(version), None),
            Err(RequestError::Invalid(reason)) => (None, Some(reason)),
        };
        let mut run = UpdateRun::start(id, self.current.clone(), to.clone(), self.host.now());
        self.say(format!(
            "update requested: {} → {}",
            self.current,
            to.as_ref()
                .map_or_else(|| "?".to_owned(), ToString::to_string)
        ));
        self.record(&run);
        if let Some(reason) = refused {
            self.fail(&mut run, format!("refused the request: {reason}"));
            return Some(run);
        }
        let Some(to) = to else {
            return Some(run);
        };
        if to <= self.current {
            self.fail(
                &mut run,
                format!(
                    "refused {to}: not newer than the installed version {} (never downgrades)",
                    self.current
                ),
            );
            return Some(run);
        }
        self.apply(&mut run, &to).await;
        let _ = std::fs::remove_dir_all(self.staging());
        Some(run)
    }

    async fn apply(&mut self, run: &mut UpdateRun, to: &Version) {
        self.advance(run, UpdatePhase::Downloading);
        let binaries: Vec<&str> = BINARIES
            .into_iter()
            .filter(|name| self.paths.bin_dir.join(name).is_file())
            .collect();
        if binaries.is_empty() {
            self.fail(
                run,
                format!("no Zefir binary in {}", self.paths.bin_dir.display()),
            );
            return;
        }
        let mut units = Vec::new();
        for unit in UNITS {
            match self.host.unit_state(unit).await {
                Ok(state) if state.active => units.push(unit),
                Ok(_) => {}
                Err(err) => {
                    self.fail(run, err);
                    return;
                }
            }
        }
        if let Err(err) = self.stage(to, &binaries).await {
            self.fail(run, err);
            return;
        }
        self.advance(run, UpdatePhase::Installing);
        let mut replaced = Vec::new();
        for name in &binaries {
            if let Err(err) = self.install(name) {
                self.fail(run, format!("cannot install {name}: {err}"));
                self.roll_back(run, &replaced, &units).await;
                return;
            }
            replaced.push(*name);
        }
        self.advance(run, UpdatePhase::Restarting);
        if let Err(err) = self.restart(&units).await {
            self.fail(run, err);
            self.roll_back(run, &replaced, &units).await;
            return;
        }
        self.advance(run, UpdatePhase::Checking);
        if let Err(err) = self.healthy(&units).await {
            self.fail(run, err);
            self.roll_back(run, &replaced, &units).await;
            return;
        }
        self.advance(run, UpdatePhase::Succeeded);
        self.say(format!("{to} is running"));
    }

    /// Downloads and verifies every binary into the staging directory.
    async fn stage(&mut self, to: &Version, binaries: &[&str]) -> Result<(), String> {
        let staging = self.staging();
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&staging)
            .map_err(|e| format!("cannot create {}: {e}", staging.display()))?;
        let sums = self
            .downloader
            .checksums(to)
            .await
            .map_err(|e| e.to_string())?;
        for name in binaries {
            let bytes = self
                .downloader
                .binary(&sums, name, to, &self.target)
                .await
                .map_err(|e| e.to_string())?;
            let path = staging.join(name);
            write_atomic(&path, &bytes, 0o755).map_err(|e| format!("cannot stage {name}: {e}"))?;
            let printed = version_output(&path)
                .await
                .map_err(|e| format!("{name} --version: {e}"))?;
            let expected = format!("{name} {to}");
            if printed != expected {
                return Err(format!(
                    "{name} --version printed `{}`, expected `{expected}`",
                    printed.chars().take(80).collect::<String>()
                ));
            }
            self.say(format!("verified {name} {to}"));
        }
        Ok(())
    }

    /// Keeps the installed binary as `.previous`, then replaces it with the
    /// staged one.
    fn install(&mut self, name: &str) -> std::io::Result<()> {
        let target = self.paths.bin_dir.join(name);
        let current = std::fs::read(&target)?;
        write_atomic(&previous_of(&target), &current, 0o755)?;
        let staged = std::fs::read(self.staging().join(name))?;
        write_atomic(&target, &staged, 0o755)?;
        self.say(format!("installed {} (previous kept)", target.display()));
        Ok(())
    }

    async fn restart(&mut self, units: &[&str]) -> Result<(), String> {
        for unit in units {
            self.say(format!("restarting {unit}"));
            self.host.restart(unit).await?;
        }
        Ok(())
    }

    /// Waits until every unit is active (and the Control Plane answers),
    /// then checks they stay so, without automatic restarts, for the settle
    /// period.
    async fn healthy(&mut self, units: &[&str]) -> Result<(), String> {
        let health_url = if units.contains(&"zefir-control") {
            std::fs::read_to_string(&self.paths.control_config)
                .ok()
                .and_then(|config| control_health_url(&config))
        } else {
            None
        };
        let deadline = self.host.now().saturating_add(self.timings.timeout);
        let mut baseline = Vec::new();
        loop {
            baseline.clear();
            let mut ready = true;
            for unit in units {
                let state = self.host.unit_state(unit).await?;
                ready &= state.active;
                baseline.push(state.restarts);
            }
            if ready && let Some(url) = &health_url {
                ready = self.host.http_ok(url).await;
            }
            if ready {
                break;
            }
            if self.host.now() >= deadline {
                return Err(format!(
                    "the services did not become healthy within {} s",
                    self.timings.timeout.as_secs()
                ));
            }
            self.host.sleep(self.timings.interval).await;
        }
        self.host.sleep(self.timings.settle).await;
        for (unit, restarts) in units.iter().zip(&baseline) {
            let state = self.host.unit_state(unit).await?;
            if !state.active || state.restarts != *restarts {
                return Err(format!("{unit} stopped or restarted after starting"));
            }
        }
        if let Some(url) = &health_url
            && !self.host.http_ok(url).await
        {
            return Err(format!("{url} stopped answering"));
        }
        Ok(())
    }

    /// Restores the `.previous` binary of every replaced binary, restarts the
    /// units and checks them again.
    async fn roll_back(&mut self, run: &mut UpdateRun, replaced: &[&str], units: &[&str]) {
        if run.phase != UpdatePhase::RollingBack {
            return;
        }
        self.say("rolling back to the previous binaries");
        for name in replaced {
            let target = self.paths.bin_dir.join(name);
            let restored = std::fs::read(previous_of(&target))
                .and_then(|previous| write_atomic(&target, &previous, 0o755));
            if let Err(err) = restored {
                self.fail(run, format!("cannot restore {name}: {err}"));
                return;
            }
        }
        let reason = run.error.clone().unwrap_or_default();
        let checked = match self.restart(units).await {
            Ok(()) => self.healthy(units).await,
            Err(err) => Err(err),
        };
        match checked {
            Ok(()) => {
                self.advance(run, UpdatePhase::RolledBack);
                // Keep the original reason: why the new version was refused.
                run.error = Some(reason);
                self.record(run);
                self.say(format!("rolled back: {} runs again", self.current));
            }
            Err(err) => self.fail(run, format!("{reason}; the rollback failed too: {err}")),
        }
    }
}

/// `zefir update apply-staged`: runs one update with the installed paths
/// (or the overrides of `args`), logging to `log`.
///
/// # Errors
///
/// Not root with the default paths, an unsupported architecture, or a run
/// that ended `rolled_back` or `failed` (so systemd marks the unit failed).
pub async fn apply_staged(
    args: &crate::cli::ApplyStagedArgs,
    log: &mut dyn Write,
) -> Result<(), crate::CliError> {
    use crate::CliError;
    let overridden = args.request.is_some() || args.state_dir.is_some() || args.bin_dir.is_some();
    if !overridden && !rustix::process::geteuid().is_root() {
        return Err(CliError::usage(
            "run as root: zefir-updater.service runs this when the Control Plane or the agent \
             requests an update (see docs/updates.md)",
        ));
    }
    let defaults = UpdaterPaths::default();
    let paths = UpdaterPaths {
        request: args.request.clone().unwrap_or(defaults.request),
        state_dir: args.state_dir.clone().unwrap_or(defaults.state_dir),
        bin_dir: args.bin_dir.clone().unwrap_or(defaults.bin_dir),
        control_config: args
            .control_config
            .clone()
            .unwrap_or(defaults.control_config),
    };
    let release_url = args
        .release_url
        .as_deref()
        .unwrap_or(zefir_adapters::update::RELEASE_BASE_URL);
    let downloader = ReleaseDownloader::new(release_url, Duration::from_secs(300))
        .map_err(|e| CliError::usage(e.to_string()))?;
    let target =
        zefir_adapters::update::host_target().map_err(|e| CliError::Failed(e.to_string()))?;
    let current =
        Version::parse(env!("CARGO_PKG_VERSION")).map_err(|e| CliError::Failed(e.to_string()))?;
    let host = SystemHost::new().map_err(CliError::Failed)?;
    let mut updater = Updater {
        paths,
        host: &host,
        downloader,
        target: target.to_owned(),
        current,
        timings: HealthTimings::default(),
        log,
    };
    match updater.run().await {
        None => Ok(()),
        Some(run) if run.phase == UpdatePhase::Succeeded => Ok(()),
        Some(run) => Err(CliError::Failed(format!(
            "update {}: {}",
            run.phase,
            run.error.unwrap_or_default()
        ))),
    }
}
