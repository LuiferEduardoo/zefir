//! nginx's files and process, on the host or in a container.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use super::{DockerHost, HostError, tail};

/// The systemd drop-in that starts the host's nginx after Docker: once the
/// migration rebinds nginx to the edge network's gateway, that address only
/// exists when Docker runs.
pub const NGINX_DROP_IN: &str = "/etc/systemd/system/nginx.service.d/zefir-migration.conf";

/// The contents of [`NGINX_DROP_IN`].
const DROP_IN: &str = "# Written by the Zefir migration (`zefir migrate rollback` removes it):\n\
# nginx listens on the zefir-edge network's gateway, which exists once Docker runs.\n\
[Unit]\nAfter=docker.service\nWants=docker.service\n";

/// How long one command may run.
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);

/// The largest nginx file read.
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;

/// Runs `program args…`; returns its standard output, or an error with the
/// last lines of its error output.
async fn run(program: &Path, args: &[&str]) -> Result<Vec<u8>, HostError> {
    let what = format!("{} {}", program.display(), args.join(" "));
    let output = tokio::time::timeout(
        COMMAND_TIMEOUT,
        tokio::process::Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| HostError::new(format!("`{what}` timed out")))?
    .map_err(|e| HostError::new(format!("cannot run `{what}`: {e}")))?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(HostError::new(format!(
            "`{what}` failed ({}): {}",
            output.status,
            tail(&output.stderr)
        )))
    }
}

/// nginx on the host: its files directly, `nginx -t`, and `systemctl` when
/// systemd runs it (else `nginx -s`).
#[derive(Debug, Clone)]
pub struct HostNginxControl {
    program: PathBuf,
    systemctl: PathBuf,
    drop_in: PathBuf,
}

impl HostNginxControl {
    /// Controls the nginx binary at `program`.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            systemctl: PathBuf::from("systemctl"),
            drop_in: PathBuf::from(NGINX_DROP_IN),
        }
    }

    /// Uses another `systemctl` (tests).
    #[must_use]
    pub fn with_systemctl(mut self, systemctl: impl Into<PathBuf>) -> Self {
        self.systemctl = systemctl.into();
        self
    }

    /// Writes the drop-in elsewhere (tests).
    #[must_use]
    pub fn with_drop_in(mut self, drop_in: impl Into<PathBuf>) -> Self {
        self.drop_in = drop_in.into();
        self
    }

    /// Reads one of nginx's files.
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when it cannot be read or is over 4 MiB.
    pub async fn read(&self, path: &str) -> Result<String, HostError> {
        let bytes = tokio::fs::read(path)
            .await
            .map_err(|e| HostError::new(format!("cannot read {path}: {e}")))?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(HostError::new(format!("{path} is larger than 4 MiB")));
        }
        String::from_utf8(bytes).map_err(|_| HostError::new(format!("{path} is not UTF-8")))
    }

    /// Replaces the contents of one of nginx's files in place (a symbolic
    /// link is followed; the mode and owner stay).
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when it cannot be written.
    pub async fn write(&self, path: &str, contents: &str) -> Result<(), HostError> {
        tokio::fs::write(path, contents)
            .await
            .map_err(|e| HostError::new(format!("cannot write {path}: {e}")))
    }

    /// `nginx -t`.
    ///
    /// # Errors
    ///
    /// Returns nginx's complaint.
    pub async fn test(&self) -> Result<(), HostError> {
        run(&self.program, &["-t"]).await.map(|_| ())
    }

    /// Whether systemd has an `nginx` unit.
    async fn has_unit(&self) -> bool {
        run(&self.systemctl, &["cat", "nginx.service"])
            .await
            .is_ok()
    }

    /// Reloads the configuration (`systemctl reload nginx`, else
    /// `nginx -s reload`).
    ///
    /// # Errors
    ///
    /// Returns the command's failure.
    pub async fn reload(&self) -> Result<(), HostError> {
        if self.has_unit().await {
            run(&self.systemctl, &["reload", "nginx"]).await.map(|_| ())
        } else {
            run(&self.program, &["-s", "reload"]).await.map(|_| ())
        }
    }

    /// Stops nginx and keeps it from starting at boot
    /// (`systemctl disable --now nginx`, else `nginx -s quit`).
    ///
    /// # Errors
    ///
    /// Returns the command's failure.
    pub async fn stop(&self) -> Result<(), HostError> {
        if self.has_unit().await {
            run(&self.systemctl, &["disable", "--now", "nginx"])
                .await
                .map(|_| ())
        } else {
            run(&self.program, &["-s", "quit"]).await.map(|_| ())
        }
    }

    /// Undoes [`Self::stop`] (`systemctl enable --now nginx`, else starts
    /// `nginx`).
    ///
    /// # Errors
    ///
    /// Returns the command's failure.
    pub async fn start(&self) -> Result<(), HostError> {
        if self.has_unit().await {
            run(&self.systemctl, &["enable", "--now", "nginx"])
                .await
                .map(|_| ())
        } else {
            run(&self.program, &[]).await.map(|_| ())
        }
    }

    /// Writes (`on`) or removes [`NGINX_DROP_IN`], then reloads systemd's
    /// units. Without an `nginx` unit, does nothing.
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when the file or `systemctl daemon-reload`
    /// fails.
    pub async fn order_after_docker(&self, on: bool) -> Result<(), HostError> {
        if !self.has_unit().await {
            return Ok(());
        }
        let path = &self.drop_in;
        if on {
            if let Some(dir) = path.parent() {
                tokio::fs::create_dir_all(dir)
                    .await
                    .map_err(|e| HostError::new(format!("cannot create {}: {e}", dir.display())))?;
            }
            tokio::fs::write(path, DROP_IN)
                .await
                .map_err(|e| HostError::new(format!("cannot write {}: {e}", path.display())))?;
        } else {
            match tokio::fs::remove_file(path).await {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                    return Err(HostError::new(format!(
                        "cannot remove {}: {e}",
                        path.display()
                    )));
                }
                _ => {}
            }
        }
        run(&self.systemctl, &["daemon-reload"]).await.map(|_| ())
    }
}

/// nginx in a container: its files and commands through `docker exec`, the
/// process through the container.
#[derive(Debug, Clone)]
pub struct ContainerNginxControl {
    docker: DockerHost,
    container: String,
}

impl ContainerNginxControl {
    /// nginx in `container`.
    #[must_use]
    pub fn new(docker: DockerHost, container: impl Into<String>) -> Self {
        Self {
            docker,
            container: container.into(),
        }
    }

    /// The container.
    #[must_use]
    pub fn container(&self) -> &str {
        &self.container
    }

    async fn exec(&self, cmd: &[&str], stdin: Option<&[u8]>) -> Result<Vec<u8>, HostError> {
        let output = self.docker.exec(&self.container, cmd, stdin).await?;
        if output.code == 0 {
            Ok(output.stdout)
        } else {
            Err(HostError::new(format!(
                "`{}` in {} failed (exit code {}): {}",
                cmd.join(" "),
                self.container,
                output.code,
                tail(&output.stderr)
            )))
        }
    }

    /// Reads one of nginx's files (`cat`).
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when it cannot be read or is over 4 MiB.
    pub async fn read(&self, path: &str) -> Result<String, HostError> {
        let bytes = self.exec(&["cat", "--", path], None).await?;
        if bytes.len() > MAX_FILE_BYTES {
            return Err(HostError::new(format!("{path} is larger than 4 MiB")));
        }
        String::from_utf8(bytes).map_err(|_| HostError::new(format!("{path} is not UTF-8")))
    }

    /// Replaces the contents of one of nginx's files in place (`cat >`, so a
    /// file bind-mounted from the host is written through).
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when it cannot be written.
    pub async fn write(&self, path: &str, contents: &str) -> Result<(), HostError> {
        self.exec(
            &["sh", "-c", "cat > \"$1\"", "sh", path],
            Some(contents.as_bytes()),
        )
        .await
        .map(|_| ())
    }

    /// `nginx -t` in the container.
    ///
    /// # Errors
    ///
    /// Returns nginx's complaint.
    pub async fn test(&self) -> Result<(), HostError> {
        self.exec(&["nginx", "-t"], None).await.map(|_| ())
    }

    /// `nginx -s reload` in the container.
    ///
    /// # Errors
    ///
    /// Returns nginx's complaint.
    pub async fn reload(&self) -> Result<(), HostError> {
        self.exec(&["nginx", "-s", "reload"], None)
            .await
            .map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake `systemctl` and `nginx` recording their arguments.
    struct Fakes {
        dir: tempfile::TempDir,
    }

    impl Fakes {
        fn new(has_unit: bool) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = tempfile::tempdir().unwrap();
            let log = dir.path().join("log");
            for (name, extra) in [
                (
                    "systemctl",
                    if has_unit {
                        ""
                    } else {
                        "[ \"$1\" = cat ] && exit 1\n"
                    },
                ),
                (
                    "nginx",
                    "[ \"$1\" = -t ] && [ -e \"$0.broken\" ] && { echo 'emerg: bad' >&2; exit 1; }\n",
                ),
            ] {
                let path = dir.path().join(name);
                std::fs::write(
                    &path,
                    format!(
                        "#!/bin/sh\necho \"{name} $*\" >> {}\n{extra}exit 0\n",
                        log.display()
                    ),
                )
                .unwrap();
                std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
            Self { dir }
        }

        fn control(&self) -> HostNginxControl {
            HostNginxControl::new(self.dir.path().join("nginx"))
                .with_systemctl(self.dir.path().join("systemctl"))
                .with_drop_in(self.dir.path().join("nginx.service.d/zefir.conf"))
        }

        fn log(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.path().join("log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .filter(|l| !l.starts_with("systemctl cat"))
                .collect()
        }
    }

    #[tokio::test]
    async fn uses_systemctl_when_systemd_runs_nginx() {
        let fakes = Fakes::new(true);
        let control = fakes.control();
        control.test().await.unwrap();
        control.reload().await.unwrap();
        control.stop().await.unwrap();
        control.start().await.unwrap();
        control.order_after_docker(true).await.unwrap();
        let drop_in = fakes.dir.path().join("nginx.service.d/zefir.conf");
        assert!(
            std::fs::read_to_string(&drop_in)
                .unwrap()
                .contains("After=docker.service")
        );
        control.order_after_docker(false).await.unwrap();
        assert!(!drop_in.exists());
        control.order_after_docker(false).await.unwrap();
        let nginx = fakes.dir.path().join("nginx");
        assert_eq!(
            fakes.log(),
            [
                "nginx -t".to_owned(),
                "systemctl reload nginx".to_owned(),
                "systemctl disable --now nginx".to_owned(),
                "systemctl enable --now nginx".to_owned(),
                "systemctl daemon-reload".to_owned(),
                "systemctl daemon-reload".to_owned(),
                "systemctl daemon-reload".to_owned(),
            ]
        );
        std::fs::write(nginx.with_extension("broken"), "").unwrap();
        let err = control.test().await.unwrap_err();
        assert!(err.0.contains("emerg: bad"), "{err}");
    }

    #[tokio::test]
    async fn signals_nginx_without_systemd() {
        let fakes = Fakes::new(false);
        let control = fakes.control();
        control.reload().await.unwrap();
        control.stop().await.unwrap();
        control.start().await.unwrap();
        control.order_after_docker(true).await.unwrap();
        assert_eq!(fakes.log(), ["nginx -s reload", "nginx -s quit", "nginx "]);
    }

    #[tokio::test]
    async fn reads_and_writes_files_in_place() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("site.conf");
        std::fs::write(&target, "server {}\n").unwrap();
        let link = dir.path().join("enabled.conf");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let control = HostNginxControl::new("/nonexistent/nginx");
        let link = link.to_str().unwrap();
        assert_eq!(control.read(link).await.unwrap(), "server {}\n");
        control.write(link, "# changed\n").await.unwrap();
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "# changed\n");
        assert!(std::fs::symlink_metadata(link).unwrap().is_symlink());
        assert!(control.read("/nonexistent/file").await.is_err());
        assert!(control.test().await.is_err());
    }
}
