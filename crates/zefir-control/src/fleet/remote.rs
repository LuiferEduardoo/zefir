//! [`RemoteAgent`]: a [`NodeAgent`] over a node's `Connect` stream.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures_util::StreamExt as _;
use tokio::sync::mpsc;
use zefir_agent::monitor::ServiceHealth;
use zefir_agent::shedding::ShedStatus;
use zefir_agent::wire::{
    Command, CommandKind, ControlMessage, PlainDefinition, Query, QueryKind, ReplyResult, RequestId,
};
use zefir_agent::{AgentError, DeployRequest, ServiceDefinition};
use zefir_domain::backup::{DeleteBackup, RestoreBackup, RunBackup};
use zefir_domain::monitor::{MetricSeries, MetricsQuery};
use zefir_domain::ports::{Clock, LogLine, LogOptions, LogStream, SecretCipher};
use zefir_domain::shedding::ShedPolicy;
use zefir_domain::update::Version;
use zefir_domain::{CommandId, Deployment, DesiredSecret, NodeId, NodeName, Timestamp};

use super::FleetConfig;
use super::link::{LogEvent, NodeLink, Sessions};
use crate::agent::{LogLines, NodeAgent};

/// A [`NodeAgent`] that reaches a remote node through its session with the
/// [`FleetServer`](super::FleetServer).
///
/// - Sealed secrets are opened with the Control Plane key and travel in
///   plaintext only inside the session (the agent re-seals them with its node
///   key at once).
/// - Every call fails with [`AgentError::Offline`] while the node has no
///   session ("node offline"): the request was never sent.
/// - Commands wait up to [`FleetConfig::command_timeout`]; one whose session
///   drops before its reply is sent again, with the same command id, on the
///   node's next session (the agent runs an id at most once and answers a
///   replay with the recorded reply). `deploy` is not re-sent: once handed to
///   a session it fails with [`AgentError::Unavailable`] "node disconnected;
///   the outcome is reported on reconnect" and the deployment's final state
///   reaches `cp.db` through the outbox; if the session closed before it could
///   be handed over, it fails with [`AgentError::Offline`] (nothing ran).
/// - Queries wait up to [`FleetConfig::query_timeout`] and are never re-sent.
#[derive(Clone)]
pub struct RemoteAgent {
    node: NodeId,
    name: NodeName,
    sessions: Arc<Sessions>,
    cipher: Arc<dyn SecretCipher>,
    clock: Arc<dyn Clock>,
    config: FleetConfig,
}

impl std::fmt::Debug for RemoteAgent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteAgent")
            .field("node", &self.node)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Whether a request is sent again on the node's next session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Resend {
    /// Commands other than `deploy`.
    OnReconnect,
    /// Queries and `deploy`.
    Never,
}

impl RemoteAgent {
    pub(super) fn new(
        node: NodeId,
        name: NodeName,
        sessions: Arc<Sessions>,
        cipher: Arc<dyn SecretCipher>,
        clock: Arc<dyn Clock>,
        config: FleetConfig,
    ) -> Self {
        Self {
            node,
            name,
            sessions,
            cipher,
            clock,
            config,
        }
    }

    /// The node this agent reaches.
    #[must_use]
    pub const fn node(&self) -> NodeId {
        self.node
    }

    /// The node's name.
    #[must_use]
    pub const fn name(&self) -> &NodeName {
        &self.name
    }

    /// Asks the node to update itself to `version` (its privileged updater
    /// does it; see `docs/updates.md`). Only for agents whose session
    /// advertised the `self-update` capability.
    ///
    /// # Errors
    ///
    /// Offline, the agent's refusal, or no reply in time.
    pub async fn update_agent(&self, version: &Version) -> Result<(), AgentError> {
        self.unit(CommandKind::UpdateAgent(version.clone())).await
    }

    /// Whether the node holds a session right now.
    #[must_use]
    pub fn is_connected(&self) -> bool {
        self.sessions.get(self.node).is_some()
    }

    /// The error of a request that was never sent.
    fn offline(&self) -> AgentError {
        AgentError::Offline(format!("node `{}` is offline", self.name))
    }

    fn link(&self) -> Result<Arc<NodeLink>, AgentError> {
        self.sessions.get(self.node).ok_or_else(|| self.offline())
    }

    /// Opens the sealed secrets of `definition` for the wire.
    fn plain(&self, definition: ServiceDefinition) -> Result<PlainDefinition, AgentError> {
        open_definition(self.cipher.as_ref(), definition)
    }

    fn deadline(&self, timeout: Duration) -> Timestamp {
        let wait = i64::try_from(timeout.as_millis()).unwrap_or(i64::MAX);
        Timestamp::from_millis(self.clock.now().as_millis().saturating_add(wait))
    }

    /// Sends a command and waits for its outcome.
    async fn command(&self, kind: CommandKind) -> Result<ReplyResult, AgentError> {
        let (timeout, resend) = if matches!(kind, CommandKind::Deploy { .. }) {
            (self.config.deploy_timeout, Resend::Never)
        } else {
            (self.config.command_timeout, Resend::OnReconnect)
        };
        let id = CommandId::generate();
        let command = Command {
            id,
            deadline: self.deadline(timeout),
            kind,
        };
        let request = RequestId::from(id);
        self.exchange(request, timeout, resend, || {
            ControlMessage::Command(command.clone())
        })
        .await
    }

    /// Sends a query and waits for its answer.
    async fn query(&self, kind: QueryKind) -> Result<ReplyResult, AgentError> {
        let request_id = RequestId::generate();
        let query = Query { request_id, kind };
        self.exchange(request_id, self.config.query_timeout, Resend::Never, || {
            ControlMessage::Query(query)
        })
        .await
    }

    async fn exchange(
        &self,
        request: RequestId,
        timeout: Duration,
        resend: Resend,
        message: impl Fn() -> ControlMessage,
    ) -> Result<ReplyResult, AgentError> {
        let mut opened = self.sessions.subscribe();
        let mut link = self.link()?;
        // Whether the request was handed to a session at least once: until
        // then, nothing can have run on the node.
        let mut sent = false;
        let outcome = tokio::time::timeout(timeout, async {
            loop {
                let answered = match link.request(request, message()) {
                    Ok(reply) => {
                        sent = true;
                        let _forget = Forget {
                            link: &link,
                            request,
                        };
                        reply.await.ok()
                    }
                    Err(_closed) => None,
                };
                if let Some(result) = answered {
                    return Ok(result);
                }
                if resend == Resend::Never {
                    if !sent {
                        return Err(self.offline());
                    }
                    return Err(AgentError::Unavailable(
                        "node disconnected; the outcome is reported on reconnect".to_owned(),
                    ));
                }
                link = self.next_session(&link, &mut opened).await;
            }
        })
        .await;
        outcome.unwrap_or_else(|_| {
            Err(AgentError::Unavailable(format!(
                "node `{}` did not answer within {timeout:?}",
                self.name
            )))
        })
    }

    /// Waits for a session of the node other than `previous`.
    async fn next_session(
        &self,
        previous: &Arc<NodeLink>,
        opened: &mut tokio::sync::watch::Receiver<u64>,
    ) -> Arc<NodeLink> {
        loop {
            if let Some(next) = self.sessions.get(self.node)
                && !Arc::ptr_eq(&next, previous)
                && !next.closed().is_cancelled()
            {
                return next;
            }
            if opened.changed().await.is_err() {
                // The registry outlives every agent; wait for the timeout.
                std::future::pending::<()>().await;
            }
        }
    }

    async fn unit(&self, kind: CommandKind) -> Result<(), AgentError> {
        match self.command(kind).await? {
            ReplyResult::Ok => Ok(()),
            other => Err(unexpected(other)),
        }
    }

    /// Sends a backup command, which an older agent would silently skip.
    async fn backup_command(&self, kind: CommandKind) -> Result<(), AgentError> {
        if !self.link()?.agent().can_back_up() {
            return Err(AgentError::Unavailable(format!(
                "the agent of node `{}` cannot back up databases: update it",
                self.name
            )));
        }
        self.unit(kind).await
    }

    async fn shed_command(&self, kind: CommandKind) -> Result<ShedStatus, AgentError> {
        match self.command(kind).await? {
            ReplyResult::ShedStatus(status) => Ok(status),
            other => Err(unexpected(other)),
        }
    }
}

/// Stops waiting for a reply when its caller gives up (timeout, drop).
struct Forget<'a> {
    link: &'a NodeLink,
    request: RequestId,
}

impl Drop for Forget<'_> {
    fn drop(&mut self) {
        self.link.forget(self.request);
    }
}

/// A reply of the wrong kind; an error reply is passed through.
fn unexpected(result: ReplyResult) -> AgentError {
    match result {
        ReplyResult::Error(err) => err,
        other => AgentError::Remote(format!("unexpected reply from the agent: {other:?}")),
    }
}

#[async_trait]
impl NodeAgent for RemoteAgent {
    fn is_connected(&self) -> bool {
        Self::is_connected(self)
    }

    fn supports_backups(&self) -> bool {
        self.link().is_ok_and(|link| link.agent().can_back_up())
    }

    fn supports_path_routing(&self) -> bool {
        self.link().is_ok_and(|link| link.agent().can_route_paths())
    }

    async fn run_backup(
        &self,
        definition: ServiceDefinition,
        run: RunBackup,
    ) -> Result<(), AgentError> {
        let definition = self.plain(definition)?;
        self.backup_command(CommandKind::RunBackup { run, definition })
            .await
    }

    async fn restore_backup(
        &self,
        definition: ServiceDefinition,
        restore: RestoreBackup,
    ) -> Result<(), AgentError> {
        let definition = self.plain(definition)?;
        self.backup_command(CommandKind::RestoreBackup {
            restore,
            definition,
        })
        .await
    }

    async fn delete_backup(&self, delete: DeleteBackup) -> Result<(), AgentError> {
        self.backup_command(CommandKind::DeleteBackup(delete)).await
    }

    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        let kind = CommandKind::Deploy {
            deployment: request.deployment,
            release: request.release,
            definition: self.plain(request.definition)?,
            registry_auth: request.registry_auth,
        };
        match self.command(kind).await? {
            ReplyResult::Deployment(deployment) => Ok(deployment),
            other => Err(unexpected(other)),
        }
    }

    async fn recover(
        &self,
        deployment: Deployment,
        definition: ServiceDefinition,
    ) -> Result<Deployment, AgentError> {
        let kind = CommandKind::Recover {
            deployment,
            definition: self.plain(definition)?,
        };
        match self.command(kind).await? {
            ReplyResult::Deployment(deployment) => Ok(deployment),
            other => Err(unexpected(other)),
        }
    }

    async fn start(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.unit(CommandKind::Start(self.plain(definition)?)).await
    }

    async fn stop(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.unit(CommandKind::Stop(self.plain(definition)?)).await
    }

    async fn restart(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.unit(CommandKind::Restart(self.plain(definition)?))
            .await
    }

    async fn remove(&self, mut definition: ServiceDefinition) -> Result<(), AgentError> {
        // Removing containers needs no secret: none travels.
        definition.secrets.clear();
        self.unit(CommandKind::Remove(self.plain(definition)?))
            .await
    }

    async fn sync_route(&self, definition: ServiceDefinition) -> Result<(), AgentError> {
        self.unit(CommandKind::SyncRoute(self.plain(definition)?))
            .await
    }

    async fn logs(
        &self,
        definition: ServiceDefinition,
        options: LogOptions,
    ) -> Result<LogLines, AgentError> {
        let link = self.link()?;
        let (stream_id, events) = link
            .open_logs(definition.service.id, options)
            .map_err(|_| self.offline())?;
        let reader = LogReader {
            link,
            stream_id,
            events,
            ready: VecDeque::new(),
            done: false,
        };
        Ok(futures_util::stream::unfold(reader, LogReader::next).boxed())
    }

    async fn metrics(&self, query: MetricsQuery) -> Result<MetricSeries, AgentError> {
        match self.query(QueryKind::Metrics(query)).await? {
            ReplyResult::MetricSeries(series) => Ok(series),
            other => Err(unexpected(other)),
        }
    }

    async fn health(&self) -> Result<Vec<ServiceHealth>, AgentError> {
        match self.query(QueryKind::Health).await? {
            ReplyResult::Health(health) => Ok(health),
            other => Err(unexpected(other)),
        }
    }

    async fn shedding(&self) -> Result<ShedStatus, AgentError> {
        match self.query(QueryKind::Shedding).await? {
            ReplyResult::ShedStatus(status) => Ok(status),
            other => Err(unexpected(other)),
        }
    }

    async fn set_shed_policy(&self, policy: ShedPolicy) -> Result<ShedStatus, AgentError> {
        self.shed_command(CommandKind::SetShedPolicy(policy)).await
    }

    async fn reset_shed_policy(&self) -> Result<ShedStatus, AgentError> {
        self.shed_command(CommandKind::ResetShedPolicy).await
    }

    async fn release_all_shed(&self) -> Result<ShedStatus, AgentError> {
        self.shed_command(CommandKind::ReleaseAllShed).await
    }

    async fn pause_shedding(&self, paused: bool) -> Result<ShedStatus, AgentError> {
        self.shed_command(CommandKind::PauseShedding(paused)).await
    }
}

/// Reads one remote log stream; dropping it closes the stream on the node.
struct LogReader {
    link: Arc<NodeLink>,
    stream_id: u64,
    events: mpsc::Receiver<LogEvent>,
    ready: VecDeque<Result<LogLine, AgentError>>,
    done: bool,
}

impl LogReader {
    async fn next(mut self) -> Option<(Result<LogLine, AgentError>, Self)> {
        loop {
            if let Some(item) = self.ready.pop_front() {
                return Some((item, self));
            }
            if self.done {
                return None;
            }
            match self.events.recv().await {
                Some(LogEvent::Lines { lines, dropped }) => {
                    if dropped > 0 {
                        self.ready.push_back(Ok(dropped_marker(dropped)));
                    }
                    self.ready.extend(lines.into_iter().map(Ok));
                }
                Some(LogEvent::End(error)) => {
                    self.done = true;
                    self.ready.extend(error.map(Err));
                }
                None => {
                    self.done = true;
                    self.ready.push_back(Err(AgentError::Unavailable(format!(
                        "node `{}` disconnected",
                        self.link.name()
                    ))));
                }
            }
        }
    }
}

impl Drop for LogReader {
    fn drop(&mut self) {
        if !self.done {
            self.link.close_logs(self.stream_id);
        }
    }
}

/// The line standing for `dropped` lines lost because the stream lagged.
fn dropped_marker(dropped: u64) -> LogLine {
    LogLine {
        stream: LogStream::Stderr,
        message: format!("[zefir] {dropped} log lines dropped: the reader fell behind"),
        at: None,
    }
}

/// Opens the sealed secrets of `definition` with the Control Plane key, for the
/// wire (commands and desired-state snapshots).
///
/// # Errors
///
/// [`AgentError::Secret`] if a secret does not open.
pub fn open_definition(
    cipher: &dyn SecretCipher,
    definition: ServiceDefinition,
) -> Result<PlainDefinition, AgentError> {
    let mut secrets = Vec::with_capacity(definition.secrets.len());
    for (key, secret) in definition.secrets {
        let value = cipher
            .open(&secret.sealed, &secret.scope.associated_data(&key))
            .map_err(|source| AgentError::Secret {
                key: key.clone(),
                source,
            })?;
        secrets.push(DesiredSecret {
            scope: secret.scope,
            key,
            value,
        });
    }
    Ok(PlainDefinition {
        project: definition.project,
        service: definition.service,
        domains: definition.domains,
        secrets,
    })
}

#[cfg(test)]
mod tests {
    use super::dropped_marker;
    use zefir_domain::ports::LogStream;

    #[test]
    fn dropped_lines_are_reported_on_stderr() {
        let marker = dropped_marker(7);
        assert_eq!(marker.stream, LogStream::Stderr);
        assert!(marker.message.contains("7 log lines dropped"));
        assert_eq!(marker.at, None);
    }
}
