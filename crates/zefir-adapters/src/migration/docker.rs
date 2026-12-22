//! [`DockerHost`]: the Docker operations of the migration.

use std::net::IpAddr;
use std::time::Duration;

use bollard::Docker;
use bollard::container::LogOutput;
use bollard::exec::{CreateExecOptions, StartExecResults};
use bollard::models::{
    ContainerUpdateBody, NetworkConnectRequest, NetworkDisconnectRequest, RestartPolicy,
    RestartPolicyNameEnum,
};
use bollard::query_parameters::{RemoveContainerOptions, StopContainerOptions};
use futures_util::StreamExt;
use tokio::io::AsyncWriteExt;

use super::HostError;

/// The largest output kept from a `docker exec`.
const MAX_EXEC_OUTPUT: usize = 16 * 1024 * 1024;

/// What `docker inspect` says about a container.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InspectedContainer {
    /// The container is running.
    pub running: bool,
    /// Its restart policy (`no`, `always`, `unless-stopped`, `on-failure`).
    pub restart_policy: String,
    /// Host ports it publishes.
    pub published_ports: Vec<u16>,
    /// The networks it is connected to.
    pub networks: Vec<String>,
    /// The full `docker inspect` document, as JSON (for the backup).
    pub json: String,
}

/// The result of a `docker exec`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExecOutput {
    /// The exit code (`-1` when Docker does not report one).
    pub code: i64,
    /// Standard output.
    pub stdout: Vec<u8>,
    /// Standard error.
    pub stderr: Vec<u8>,
}

/// Docker operations on the containers a migration touches.
#[derive(Debug, Clone)]
pub struct DockerHost {
    docker: Docker,
}

fn failed(what: &str) -> impl Fn(bollard::errors::Error) -> HostError + '_ {
    move |e| HostError::new(format!("{what}: {e}"))
}

fn is_not_found(err: &bollard::errors::Error) -> bool {
    matches!(
        err,
        bollard::errors::Error::DockerResponseServerError {
            status_code: 404,
            ..
        }
    )
}

impl DockerHost {
    /// Uses `docker`.
    #[must_use]
    pub fn new(docker: Docker) -> Self {
        Self { docker }
    }

    /// The local Docker daemon (honors `DOCKER_HOST`).
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] if the client cannot be configured.
    pub fn connect_local() -> Result<Self, HostError> {
        Docker::connect_with_local_defaults()
            .map(Self::new)
            .map_err(|e| HostError::new(format!("cannot reach Docker: {e}")))
    }

    /// The client.
    #[must_use]
    pub fn docker(&self) -> &Docker {
        &self.docker
    }

    /// Inspects `name`; `None` when it does not exist.
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when Docker fails.
    pub async fn inspect(&self, name: &str) -> Result<Option<InspectedContainer>, HostError> {
        let info = match self.docker.inspect_container(name, None).await {
            Ok(info) => info,
            Err(e) if is_not_found(&e) => return Ok(None),
            Err(e) => return Err(HostError::new(format!("docker inspect {name}: {e}"))),
        };
        let json = serde_json::to_string_pretty(&info)
            .map_err(|e| HostError::new(format!("docker inspect {name}: {e}")))?;
        let running = info.state.as_ref().and_then(|s| s.running).unwrap_or(false);
        let host = info.host_config.as_ref();
        let restart_policy = host
            .and_then(|h| h.restart_policy.as_ref())
            .and_then(|p| p.name)
            .map_or_else(|| "no".to_owned(), |name| policy_name(name).to_owned());
        let mut published_ports: Vec<u16> = info
            .network_settings
            .as_ref()
            .and_then(|n| n.ports.as_ref())
            .into_iter()
            .chain(host.and_then(|h| h.port_bindings.as_ref()))
            .flat_map(|ports| ports.values().flatten().flatten())
            .filter_map(|binding| binding.host_port.as_deref()?.parse().ok())
            .collect();
        published_ports.sort_unstable();
        published_ports.dedup();
        let mut networks: Vec<String> = info
            .network_settings
            .as_ref()
            .and_then(|n| n.networks.as_ref())
            .map(|n| n.keys().cloned().collect())
            .unwrap_or_default();
        networks.sort();
        Ok(Some(InspectedContainer {
            running,
            restart_policy,
            published_ports,
            networks,
            json,
        }))
    }

    /// Stops `name` gracefully (`SIGTERM`, then `SIGKILL` after `grace`).
    /// Stopping a stopped container is not an error.
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when Docker fails.
    pub async fn stop(&self, name: &str, grace: Duration) -> Result<(), HostError> {
        let options = StopContainerOptions {
            t: Some(i32::try_from(grace.as_secs()).unwrap_or(i32::MAX)),
            ..StopContainerOptions::default()
        };
        self.docker
            .stop_container(name, Some(options))
            .await
            .map(|_| ())
            .map_err(failed(&format!("docker stop {name}")))
    }

    /// Starts `name`. Starting a running container is not an error.
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when Docker fails.
    pub async fn start(&self, name: &str) -> Result<(), HostError> {
        self.docker
            .start_container(name, None)
            .await
            .map(|_| ())
            .map_err(failed(&format!("docker start {name}")))
    }

    /// Removes the stopped container `name`, **never its volumes** (not even
    /// anonymous ones) and never a running container.
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when Docker fails (for example because the
    /// container runs).
    pub async fn remove(&self, name: &str) -> Result<(), HostError> {
        let options = RemoveContainerOptions {
            v: false,
            force: false,
            link: false,
        };
        self.docker
            .remove_container(name, Some(options))
            .await
            .map_err(failed(&format!("docker rm {name}")))
    }

    /// Sets the restart policy of `name` (`no`, `always`, `unless-stopped`,
    /// `on-failure`).
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] for an unknown policy or when Docker fails.
    pub async fn set_restart_policy(&self, name: &str, policy: &str) -> Result<(), HostError> {
        let parsed = match policy {
            "no" | "" => RestartPolicyNameEnum::NO,
            "always" => RestartPolicyNameEnum::ALWAYS,
            "unless-stopped" => RestartPolicyNameEnum::UNLESS_STOPPED,
            "on-failure" => RestartPolicyNameEnum::ON_FAILURE,
            other => return Err(HostError::new(format!("unknown restart policy `{other}`"))),
        };
        let body = ContainerUpdateBody {
            restart_policy: Some(RestartPolicy {
                name: Some(parsed),
                maximum_retry_count: None,
            }),
            ..ContainerUpdateBody::default()
        };
        self.docker
            .update_container(name, body)
            .await
            .map_err(failed(&format!("docker update --restart {policy} {name}")))
    }

    /// The gateway address of `network` (the host's address on it).
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when the network is missing or has no IPv4
    /// gateway.
    pub async fn network_gateway(&self, network: &str) -> Result<IpAddr, HostError> {
        let info = self
            .docker
            .inspect_network(network, None)
            .await
            .map_err(failed(&format!("docker network inspect {network}")))?;
        info.ipam
            .and_then(|ipam| ipam.config)
            .into_iter()
            .flatten()
            .filter_map(|config| config.gateway?.parse::<IpAddr>().ok())
            .find(IpAddr::is_ipv4)
            .ok_or_else(|| HostError::new(format!("network {network} has no IPv4 gateway")))
    }

    /// Connects `container` to `network`; already connected is not an error.
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when Docker fails.
    pub async fn connect(&self, network: &str, container: &str) -> Result<(), HostError> {
        let request = NetworkConnectRequest {
            container: container.to_owned(),
            endpoint_config: None,
        };
        match self.docker.connect_network(network, request).await {
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 403,
                message,
            }) if message.contains("already exists") => Ok(()),
            other => other.map_err(failed(&format!(
                "docker network connect {network} {container}"
            ))),
        }
    }

    /// Disconnects `container` from `network`; not connected is not an
    /// error.
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when Docker fails.
    pub async fn disconnect(&self, network: &str, container: &str) -> Result<(), HostError> {
        let request = NetworkDisconnectRequest {
            container: container.to_owned(),
            force: Some(false),
        };
        match self.docker.disconnect_network(network, request).await {
            Err(bollard::errors::Error::DockerResponseServerError {
                status_code: 403 | 404,
                ..
            }) => Ok(()),
            other => other.map_err(failed(&format!(
                "docker network disconnect {network} {container}"
            ))),
        }
    }

    /// Runs `cmd` in `container`, writing `stdin` to it when given, and
    /// returns its exit code and output.
    ///
    /// # Errors
    ///
    /// Returns a [`HostError`] when Docker fails or the output exceeds 16 MiB
    /// (a non-zero exit code is not an error).
    pub async fn exec(
        &self,
        container: &str,
        cmd: &[&str],
        stdin: Option<&[u8]>,
    ) -> Result<ExecOutput, HostError> {
        let what = format!("docker exec {container} {}", cmd.join(" "));
        let exec = self
            .docker
            .create_exec(
                container,
                CreateExecOptions {
                    attach_stdin: Some(stdin.is_some()),
                    attach_stdout: Some(true),
                    attach_stderr: Some(true),
                    cmd: Some(cmd.to_vec()),
                    ..Default::default()
                },
            )
            .await
            .map_err(failed(&what))?;
        let StartExecResults::Attached {
            mut output,
            mut input,
        } = self
            .docker
            .start_exec(&exec.id, None)
            .await
            .map_err(failed(&what))?
        else {
            return Err(HostError::new(format!("{what}: did not attach")));
        };
        if let Some(bytes) = stdin {
            input
                .write_all(bytes)
                .await
                .map_err(|e| HostError::new(format!("{what}: {e}")))?;
            input
                .shutdown()
                .await
                .map_err(|e| HostError::new(format!("{what}: {e}")))?;
        }
        drop(input);
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        while let Some(chunk) = output.next().await {
            match chunk.map_err(failed(&what))? {
                LogOutput::StdOut { message } | LogOutput::Console { message } => {
                    stdout.extend_from_slice(&message);
                }
                LogOutput::StdErr { message } => stderr.extend_from_slice(&message),
                LogOutput::StdIn { .. } => {}
            }
            if stdout.len() + stderr.len() > MAX_EXEC_OUTPUT {
                return Err(HostError::new(format!(
                    "{what}: more than 16 MiB of output"
                )));
            }
        }
        let status = self
            .docker
            .inspect_exec(&exec.id)
            .await
            .map_err(failed(&what))?;
        Ok(ExecOutput {
            code: status.exit_code.unwrap_or(-1),
            stdout,
            stderr,
        })
    }
}

fn policy_name(name: RestartPolicyNameEnum) -> &'static str {
    match name {
        RestartPolicyNameEnum::ALWAYS => "always",
        RestartPolicyNameEnum::UNLESS_STOPPED => "unless-stopped",
        RestartPolicyNameEnum::ON_FAILURE => "on-failure",
        RestartPolicyNameEnum::NO | RestartPolicyNameEnum::EMPTY => "no",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_restart_policies_like_the_docker_cli() {
        assert_eq!(policy_name(RestartPolicyNameEnum::ALWAYS), "always");
        assert_eq!(
            policy_name(RestartPolicyNameEnum::UNLESS_STOPPED),
            "unless-stopped"
        );
        assert_eq!(policy_name(RestartPolicyNameEnum::ON_FAILURE), "on-failure");
        assert_eq!(policy_name(RestartPolicyNameEnum::EMPTY), "no");
    }
}
