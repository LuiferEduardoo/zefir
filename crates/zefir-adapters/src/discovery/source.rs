//! [`NginxConfigSource`]s: `nginx -T` on the host or inside a container.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use bollard::Docker;
use bollard::container::LogOutput;
use bollard::exec::{CreateExecOptions, StartExecResults};
use futures_util::StreamExt;
use zefir_domain::migration::NginxConfig;
use zefir_domain::ports::{DiscoveryError, NginxConfigSource};

use super::nginx;

/// How long `nginx -T` may run.
const DUMP_TIMEOUT: Duration = Duration::from_secs(30);
/// The largest dump accepted.
const MAX_DUMP_BYTES: usize = 16 * 1024 * 1024;
/// Where nginx usually lives besides `PATH` (`sbin` directories are often
/// missing from a non-root `PATH`).
const SBIN_DIRS: &[&str] = &[
    "/usr/sbin",
    "/usr/local/sbin",
    "/usr/local/nginx/sbin",
    "/sbin",
];

/// Reads a source and parses its dump.
///
/// # Errors
///
/// Returns the source's [`DiscoveryError`], or [`DiscoveryError::Parse`] when
/// the dump is not a valid configuration.
pub async fn load(source: &dyn NginxConfigSource) -> Result<NginxConfig, DiscoveryError> {
    let dump = source.dump().await?;
    nginx::parse(&dump).map_err(|e| DiscoveryError::Parse(e.to_string()))
}

/// The last lines of nginx's error output, for an error message.
fn tail(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
    lines[lines.len().saturating_sub(3)..].join(" / ")
}

/// Runs the host's `nginx -T`.
#[derive(Debug, Clone)]
pub struct HostNginx {
    program: PathBuf,
}

impl HostNginx {
    /// Uses the `nginx` binary at `program`.
    #[must_use]
    pub fn new(program: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
        }
    }

    /// Finds an executable `nginx` on `PATH` or in the usual `sbin`
    /// directories; `None` when nginx is not installed on the host.
    #[must_use]
    pub fn find() -> Option<Self> {
        let path = std::env::var_os("PATH").unwrap_or_default();
        std::env::split_paths(&path)
            .chain(SBIN_DIRS.iter().map(PathBuf::from))
            .map(|dir| dir.join("nginx"))
            .find(|candidate| is_executable(candidate))
            .map(Self::new)
    }

    /// The binary.
    #[must_use]
    pub fn program(&self) -> &Path {
        &self.program
    }
}

fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[async_trait]
impl NginxConfigSource for HostNginx {
    async fn dump(&self) -> Result<String, DiscoveryError> {
        let run = tokio::process::Command::new(&self.program)
            .arg("-T")
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .output();
        let output = tokio::time::timeout(DUMP_TIMEOUT, run)
            .await
            .map_err(|_| DiscoveryError::Failed("`nginx -T` timed out".into()))?
            .map_err(|e| {
                DiscoveryError::Unavailable(format!("cannot run {}: {e}", self.program.display()))
            })?;
        if !output.status.success() {
            return Err(DiscoveryError::Failed(format!(
                "`nginx -T` failed ({}): {}",
                output.status,
                tail(&output.stderr)
            )));
        }
        if output.stdout.len() > MAX_DUMP_BYTES {
            return Err(DiscoveryError::Failed(
                "`nginx -T` printed more than 16 MiB".into(),
            ));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }
}

/// Runs `nginx -T` inside an nginx container (`docker exec <id> nginx -T`).
#[derive(Debug, Clone)]
pub struct ContainerNginx {
    docker: Docker,
    container: String,
}

impl ContainerNginx {
    /// `nginx -T` in `container` (id or name).
    #[must_use]
    pub fn new(docker: Docker, container: impl Into<String>) -> Self {
        Self {
            docker,
            container: container.into(),
        }
    }

    /// `nginx -T` in `container` through the local Docker daemon (honors
    /// `DOCKER_HOST`).
    ///
    /// # Errors
    ///
    /// Returns [`DiscoveryError::Unavailable`] if the client cannot be
    /// configured; the daemon is only contacted by [`NginxConfigSource::dump`].
    pub fn connect_local(container: impl Into<String>) -> Result<Self, DiscoveryError> {
        let docker = Docker::connect_with_local_defaults()
            .map_err(|e| DiscoveryError::Unavailable(e.to_string()))?;
        Ok(Self::new(docker, container))
    }
}

#[async_trait]
impl NginxConfigSource for ContainerNginx {
    async fn dump(&self) -> Result<String, DiscoveryError> {
        tokio::time::timeout(DUMP_TIMEOUT, self.exec())
            .await
            .map_err(|_| DiscoveryError::Failed("`nginx -T` timed out".into()))?
    }
}

impl ContainerNginx {
    async fn exec(&self) -> Result<String, DiscoveryError> {
        let failed = |e: bollard::errors::Error| {
            DiscoveryError::Failed(format!("`docker exec {} nginx -T`: {e}", self.container))
        };
        let exec = self
            .docker
            .create_exec(
                &self.container,
                CreateExecOptions {
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    cmd: Some(vec!["nginx", "-T"]),
                    ..Default::default()
                },
            )
            .await
            .map_err(failed)?;
        let StartExecResults::Attached { mut output, .. } = self
            .docker
            .start_exec(&exec.id, None)
            .await
            .map_err(failed)?
        else {
            return Err(DiscoveryError::Failed("`nginx -T` did not attach".into()));
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        while let Some(chunk) = output.next().await {
            match chunk.map_err(failed)? {
                LogOutput::StdOut { message } | LogOutput::Console { message } => {
                    stdout.extend_from_slice(&message);
                }
                LogOutput::StdErr { message } => stderr.extend_from_slice(&message),
                LogOutput::StdIn { .. } => {}
            }
            if stdout.len() > MAX_DUMP_BYTES {
                return Err(DiscoveryError::Failed(
                    "`nginx -T` printed more than 16 MiB".into(),
                ));
            }
        }
        let status = self.docker.inspect_exec(&exec.id).await.map_err(failed)?;
        match status.exit_code {
            Some(0) => Ok(String::from_utf8_lossy(&stdout).into_owned()),
            code => Err(DiscoveryError::Failed(format!(
                "`nginx -T` in {} failed (exit code {}): {}",
                self.container,
                code.map_or_else(|| "unknown".to_owned(), |c| c.to_string()),
                tail(&stderr)
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(Result<String, DiscoveryError>);

    #[async_trait]
    impl NginxConfigSource for Fixed {
        async fn dump(&self) -> Result<String, DiscoveryError> {
            self.0.clone()
        }
    }

    #[tokio::test]
    async fn load_parses_the_dump_or_reports_why() {
        let ok = Fixed(Ok("http { server { server_name a.example.com; } }".into()));
        let config = load(&ok).await.unwrap();
        assert_eq!(config.sites[0].server_names, ["a.example.com"]);

        let broken = Fixed(Ok("http { server {".into()));
        let err = load(&broken).await.unwrap_err();
        assert!(
            matches!(err, DiscoveryError::Parse(ref m) if m.contains("nginx.conf:1")),
            "{err}"
        );

        let down = Fixed(Err(DiscoveryError::Unavailable("no nginx".into())));
        assert_eq!(
            load(&down).await.unwrap_err(),
            DiscoveryError::Unavailable("no nginx".into())
        );
    }

    #[tokio::test]
    async fn host_nginx_runs_the_binary_and_reports_failures() {
        let dir = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            use std::os::unix::fs::PermissionsExt;
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let ok = script(
            "ok",
            "[ \"$1\" = -T ] || exit 9\necho 'nginx: syntax is ok' >&2\necho '# configuration file /etc/nginx/nginx.conf:'\necho 'http { server { server_name b.example.com; } }'",
        );
        let config = load(&HostNginx::new(&ok)).await.unwrap();
        assert_eq!(config.sites[0].server_names, ["b.example.com"]);

        let bad = script(
            "bad",
            "echo 'line 1' >&2\necho 'nginx: [emerg] unknown directive' >&2\nexit 1",
        );
        let err = HostNginx::new(&bad).dump().await.unwrap_err();
        assert!(
            matches!(err, DiscoveryError::Failed(ref m) if m.contains("unknown directive") && m.contains("line 1")),
            "{err}"
        );

        let missing = HostNginx::new(dir.path().join("missing"));
        assert!(matches!(
            missing.dump().await.unwrap_err(),
            DiscoveryError::Unavailable(_)
        ));
        assert!(!is_executable(&dir.path().join("missing")));
        assert!(is_executable(&ok));
        assert_eq!(HostNginx::new(&ok).program(), ok.as_path());
    }

    #[test]
    fn tails_error_output() {
        assert_eq!(tail(b"a\n\nb\nc\nd\n"), "b / c / d");
        assert_eq!(tail(b""), "");
    }
}
