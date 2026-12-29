//! Session envelopes: hello, commands, queries, replies, outbox entries and logs.

use std::fmt;
use std::str::FromStr;

use uuid::Uuid;
use zefir_domain::backup::{DeleteBackup, RestoreBackup, RunBackup};
use zefir_domain::monitor::{MetricSeries, MetricsQuery};
use zefir_domain::ports::{LogLine, LogOptions, LogStream};
use zefir_domain::shedding::ShedPolicy;
use zefir_domain::update::Version;
use zefir_domain::{
    CommandId, Deployment, DesiredSnapshot, NodeId, OutboxEntry, OutboxPayload, OutboxSeq,
    RegistryAuth, Release, SecretValue, ServiceId, Timestamp, ValidationError,
    validate_registry_password, validate_registry_username,
};
use zefir_proto::v1 as pb;

use super::backup::{decode_restore, decode_run, encode_restore, encode_run};
use super::{
    FromProto, IntoProto, NodeMetrics, PlainDefinition, WireError, at, decode_all, encode_all,
    enum_mapping, parse, required,
};
use crate::AgentError;
use crate::monitor::ServiceHealth;
use crate::shedding::ShedStatus;

/// Implements the standard `TryFrom` (decode) and `From` (encode) for a type of
/// this module through [`FromProto`] / [`IntoProto`].
macro_rules! std_conversions {
    ($($app:ty => $proto:ty),+ $(,)?) => {$(
        impl TryFrom<$proto> for $app {
            type Error = WireError;

            fn try_from(proto: $proto) -> Result<Self, WireError> {
                <$app as FromProto<$proto>>::from_proto(proto)
            }
        }

        impl From<$app> for $proto {
            fn from(value: $app) -> Self {
                value.into_proto()
            }
        }
    )+};
}

std_conversions! {
    AgentMessage => pb::AgentMessage,
    ControlMessage => pb::ControlMessage,
    Hello => pb::Hello,
    Welcome => pb::Welcome,
    Command => pb::Command,
    Query => pb::Query,
    Reply => pb::Reply,
    OpenLogs => pb::OpenLogs,
    LogChunk => pb::LogChunk,
    LogEnd => pb::LogEnd,
    PlainDefinition => pb::ServiceDefinition,
    NodeMetrics => pb::Metrics,
}

// ---------------------------------------------------------------------------
// Envelopes
// ---------------------------------------------------------------------------

/// What an agent sends on its session (`AgentMessage`).
#[derive(Debug)]
pub enum AgentMessage {
    /// Opens the session.
    Hello(Hello),
    /// Liveness, sent at this time (agent clock).
    Heartbeat {
        /// When it was sent.
        at: Timestamp,
    },
    /// The latest metrics (lossy).
    Metrics(NodeMetrics),
    /// A durable outbox entry, acknowledged with [`ControlMessage::Ack`].
    Outbox(OutboxEntry),
    /// The answer to a [`Command`] or a [`Query`].
    Reply(Reply),
    /// Lines of an open log stream.
    LogChunk(LogChunk),
    /// A log stream ended.
    LogEnd(LogEnd),
}

/// What the Control Plane sends on a session (`ControlMessage`).
// Each message is decoded once and moved straight to its handler, so the size of
// the `Command` variant is not worth a box.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum ControlMessage {
    /// The session is accepted.
    Welcome(Welcome),
    /// Every outbox entry up to this sequence number is persisted.
    Ack {
        /// The highest acknowledged sequence number.
        up_to: OutboxSeq,
    },
    /// The services this node should know about (plaintext secrets inside).
    DesiredSnapshot(DesiredSnapshot),
    /// A mutating, idempotent command.
    Command(Command),
    /// A read-only query.
    Query(Query),
    /// Starts streaming the logs of a service.
    OpenLogs(OpenLogs),
    /// Stops a log stream.
    CloseLogs {
        /// The stream.
        stream_id: u64,
    },
}

impl FromProto<pb::AgentMessage> for AgentMessage {
    fn from_proto(proto: pb::AgentMessage) -> Result<Self, WireError> {
        use pb::agent_message::Message;
        Ok(match required("agent_message.message", proto.message)? {
            Message::Hello(hello) => Self::Hello(Hello::from_proto(hello)?),
            Message::Heartbeat(beat) => Self::Heartbeat { at: at(beat.at) },
            Message::Metrics(metrics) => Self::Metrics(NodeMetrics::from_proto(metrics)?),
            Message::Outbox(entry) => Self::Outbox(OutboxEntry::from_proto(entry)?),
            Message::Reply(reply) => Self::Reply(Reply::from_proto(reply)?),
            Message::LogChunk(chunk) => Self::LogChunk(LogChunk::from_proto(chunk)?),
            Message::LogEnd(end) => Self::LogEnd(LogEnd::from_proto(end)?),
        })
    }
}

impl IntoProto<pb::AgentMessage> for AgentMessage {
    fn into_proto(self) -> pb::AgentMessage {
        use pb::agent_message::Message;
        let message = match self {
            Self::Hello(hello) => Message::Hello(hello.into_proto()),
            Self::Heartbeat { at } => Message::Heartbeat(pb::Heartbeat { at: at.as_millis() }),
            Self::Metrics(metrics) => Message::Metrics(metrics.into_proto()),
            Self::Outbox(entry) => Message::Outbox(entry.into_proto()),
            Self::Reply(reply) => Message::Reply(reply.into_proto()),
            Self::LogChunk(chunk) => Message::LogChunk(chunk.into_proto()),
            Self::LogEnd(end) => Message::LogEnd(end.into_proto()),
        };
        pb::AgentMessage {
            message: Some(message),
        }
    }
}

impl FromProto<pb::ControlMessage> for ControlMessage {
    fn from_proto(proto: pb::ControlMessage) -> Result<Self, WireError> {
        use pb::control_message::Message;
        Ok(match required("control_message.message", proto.message)? {
            Message::Welcome(welcome) => Self::Welcome(Welcome::from_proto(welcome)?),
            Message::Ack(ack) => Self::Ack {
                up_to: OutboxSeq::new(ack.up_to_seq),
            },
            Message::DesiredSnapshot(snapshot) => {
                Self::DesiredSnapshot(DesiredSnapshot::from_proto(snapshot)?)
            }
            Message::Command(command) => Self::Command(Command::from_proto(command)?),
            Message::Query(query) => Self::Query(Query::from_proto(query)?),
            Message::OpenLogs(open) => Self::OpenLogs(OpenLogs::from_proto(open)?),
            Message::CloseLogs(close) => Self::CloseLogs {
                stream_id: close.stream_id,
            },
        })
    }
}

impl IntoProto<pb::ControlMessage> for ControlMessage {
    fn into_proto(self) -> pb::ControlMessage {
        use pb::control_message::Message;
        let message = match self {
            Self::Welcome(welcome) => Message::Welcome(welcome.into_proto()),
            Self::Ack { up_to } => Message::Ack(pb::Ack {
                up_to_seq: up_to.get(),
            }),
            Self::DesiredSnapshot(snapshot) => Message::DesiredSnapshot(snapshot.into_proto()),
            Self::Command(command) => Message::Command(command.into_proto()),
            Self::Query(query) => Message::Query(query.into_proto()),
            Self::OpenLogs(open) => Message::OpenLogs(open.into_proto()),
            Self::CloseLogs { stream_id } => Message::CloseLogs(pb::CloseLogs { stream_id }),
        };
        pb::ControlMessage {
            message: Some(message),
        }
    }
}

// ---------------------------------------------------------------------------
// Session setup
// ---------------------------------------------------------------------------

/// Opens a session (`Hello`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hello {
    /// The agent version (semver; checked by the Control Plane).
    pub agent_version: String,
    /// The desired-state revision the agent holds for each service.
    pub desired_revisions: Vec<(ServiceId, i64)>,
    /// The highest outbox sequence number the agent has written
    /// ([`OutboxSeq::ZERO`] when it never wrote one).
    pub outbox_head: OutboxSeq,
    /// What the agent can do beyond the base protocol (for example
    /// [`zefir_domain::update::SELF_UPDATE_CAPABILITY`]); empty for older
    /// agents.
    pub capabilities: Vec<String>,
}

impl FromProto<pb::Hello> for Hello {
    fn from_proto(proto: pb::Hello) -> Result<Self, WireError> {
        let desired_revisions = proto
            .desired_revisions
            .iter()
            .map(|r| {
                Ok((
                    parse("hello.desired_revisions.service_id", &r.service_id)?,
                    r.revision,
                ))
            })
            .collect::<Result<_, WireError>>()?;
        Ok(Self {
            agent_version: proto.agent_version,
            desired_revisions,
            outbox_head: OutboxSeq::new(proto.outbox_head),
            capabilities: proto.capabilities,
        })
    }
}

impl IntoProto<pb::Hello> for Hello {
    fn into_proto(self) -> pb::Hello {
        pb::Hello {
            agent_version: self.agent_version,
            desired_revisions: self
                .desired_revisions
                .into_iter()
                .map(|(id, revision)| pb::DesiredRevision {
                    service_id: id.to_string(),
                    revision,
                })
                .collect(),
            outbox_head: self.outbox_head.get(),
            capabilities: self.capabilities,
        }
    }
}

/// Accepts a session (`Welcome`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Welcome {
    /// The node id, as derived from the peer certificate.
    pub node_id: NodeId,
    /// The Control Plane clock, for skew diagnostics.
    pub server_time: Timestamp,
    /// The Control Plane version; `None` from older Control Planes (or an
    /// unparsable one).
    pub control_version: Option<Version>,
}

impl FromProto<pb::Welcome> for Welcome {
    fn from_proto(proto: pb::Welcome) -> Result<Self, WireError> {
        Ok(Self {
            node_id: parse("welcome.node_id", &proto.node_id)?,
            server_time: at(proto.server_time),
            control_version: Version::parse(&proto.control_version).ok(),
        })
    }
}

impl IntoProto<pb::Welcome> for Welcome {
    fn into_proto(self) -> pb::Welcome {
        pb::Welcome {
            node_id: self.node_id.to_string(),
            server_time: self.server_time.as_millis(),
            control_version: self
                .control_version
                .map(|v| v.to_string())
                .unwrap_or_default(),
        }
    }
}

// ---------------------------------------------------------------------------
// Commands, queries and replies
// ---------------------------------------------------------------------------

/// Correlates a [`Reply`] with its [`Command`] (the command id) or [`Query`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RequestId(Uuid);

impl RequestId {
    /// A new, time-ordered (`UUIDv7`) id for a query.
    #[must_use]
    pub fn generate() -> Self {
        Self(Uuid::now_v7())
    }
}

impl From<CommandId> for RequestId {
    /// A command's reply carries its command id.
    fn from(id: CommandId) -> Self {
        Self(id.as_uuid())
    }
}

impl fmt::Display for RequestId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl FromStr for RequestId {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s)
            .map(Self)
            .map_err(|e| ValidationError::new("request id", s, e.to_string()))
    }
}

/// A mutating command (`Command`). The agent applies a [`CommandId`] at most
/// once and answers with a [`Reply`] whose request id is the command id.
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    /// Identifies the command (`UUIDv7`).
    pub id: CommandId,
    /// When the Control Plane stops waiting for the reply.
    pub deadline: Timestamp,
    /// What to do.
    pub kind: CommandKind,
}

/// What a [`Command`] does. `Debug` never shows a secret value.
#[derive(Debug, Clone, PartialEq)]
pub enum CommandKind {
    /// Runs a queued deployment to completion; replies
    /// [`ReplyResult::Deployment`].
    Deploy {
        /// The deployment, queued.
        deployment: Deployment,
        /// The release to roll out.
        release: Release,
        /// The service.
        definition: PlainDefinition,
        /// The credential of the image's registry (plaintext; never stored
        /// by the agent).
        registry_auth: Option<RegistryAuth>,
    },
    /// Cleans up a deployment interrupted by a restart; replies
    /// [`ReplyResult::Deployment`].
    Recover {
        /// The interrupted deployment.
        deployment: Deployment,
        /// The service.
        definition: PlainDefinition,
    },
    /// Starts the live container; replies [`ReplyResult::Ok`].
    Start(PlainDefinition),
    /// Stops the live container; replies [`ReplyResult::Ok`].
    Stop(PlainDefinition),
    /// Restarts the live container; replies [`ReplyResult::Ok`].
    Restart(PlainDefinition),
    /// Removes every container and the route; replies [`ReplyResult::Ok`].
    Remove(PlainDefinition),
    /// Re-publishes the route; replies [`ReplyResult::Ok`].
    SyncRoute(PlainDefinition),
    /// Overrides the shedding policy; replies [`ReplyResult::ShedStatus`].
    SetShedPolicy(ShedPolicy),
    /// Drops the policy override; replies [`ReplyResult::ShedStatus`].
    ResetShedPolicy,
    /// Restores every shed service; replies [`ReplyResult::ShedStatus`].
    ReleaseAllShed,
    /// Pauses (`true`) or resumes automatic shedding; replies
    /// [`ReplyResult::ShedStatus`].
    PauseShedding(bool),
    /// Asks the node's privileged updater for this release (a strict
    /// `MAJOR.MINOR.PATCH`); replies [`ReplyResult::Ok`] once requested.
    UpdateAgent(Version),
    /// Starts a database backup; replies [`ReplyResult::Ok`] once accepted.
    RunBackup {
        /// What to back up and where to (the destination's credential is
        /// plaintext; never stored by the agent).
        run: RunBackup,
        /// The service.
        definition: PlainDefinition,
    },
    /// Starts restoring a backup; replies [`ReplyResult::Ok`] once accepted.
    RestoreBackup {
        /// What to restore, like [`Self::RunBackup`].
        restore: RestoreBackup,
        /// The service.
        definition: PlainDefinition,
    },
    /// Deletes one stored backup; replies [`ReplyResult::Ok`].
    DeleteBackup(DeleteBackup),
}

impl CommandKind {
    /// A short name for diagnostics and [`zefir_domain::AppliedCommand::kind`]
    /// (for example `"deploy"`).
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Deploy { .. } => "deploy",
            Self::Recover { .. } => "recover",
            Self::Start(_) => "start",
            Self::Stop(_) => "stop",
            Self::Restart(_) => "restart",
            Self::Remove(_) => "remove",
            Self::SyncRoute(_) => "sync_route",
            Self::SetShedPolicy(_) => "set_shed_policy",
            Self::ResetShedPolicy => "reset_shed_policy",
            Self::ReleaseAllShed => "release_all_shed",
            Self::PauseShedding(_) => "pause_shedding",
            Self::UpdateAgent(_) => "update_agent",
            Self::RunBackup { .. } => "run_backup",
            Self::RestoreBackup { .. } => "restore_backup",
            Self::DeleteBackup(_) => "delete_backup",
        }
    }
}

impl FromProto<pb::RegistryAuth> for RegistryAuth {
    fn from_proto(proto: pb::RegistryAuth) -> Result<Self, WireError> {
        let password = SecretValue::new(proto.password);
        validate_registry_username(&proto.username).map_err(|source| WireError::Invalid {
            field: "registry_auth.username",
            source,
        })?;
        validate_registry_password(&password).map_err(|source| WireError::Invalid {
            field: "registry_auth.password",
            source,
        })?;
        Ok(Self {
            host: parse("registry_auth.host", &proto.host)?,
            username: proto.username,
            password,
        })
    }
}

impl IntoProto<pb::RegistryAuth> for RegistryAuth {
    fn into_proto(self) -> pb::RegistryAuth {
        pb::RegistryAuth {
            host: self.host.to_string(),
            username: self.username,
            password: self.password.expose().to_vec(),
        }
    }
}

/// Decodes the definition of a lifecycle command.
fn target(proto: pb::ServiceTarget) -> Result<PlainDefinition, WireError> {
    PlainDefinition::from_proto(required("target.definition", proto.definition)?)
}

/// Encodes the definition of a lifecycle command.
fn encode_target(definition: PlainDefinition) -> pb::ServiceTarget {
    pb::ServiceTarget {
        definition: Some(definition.into_proto()),
    }
}

impl FromProto<pb::Command> for Command {
    fn from_proto(proto: pb::Command) -> Result<Self, WireError> {
        use pb::command::Kind;
        let kind = match required("command.kind", proto.kind)? {
            Kind::Deploy(deploy) => CommandKind::Deploy {
                deployment: FromProto::from_proto(required(
                    "deploy.deployment",
                    deploy.deployment,
                )?)?,
                release: FromProto::from_proto(required("deploy.release", deploy.release)?)?,
                definition: FromProto::from_proto(required(
                    "deploy.definition",
                    deploy.definition,
                )?)?,
                registry_auth: deploy
                    .registry_auth
                    .map(RegistryAuth::from_proto)
                    .transpose()?,
            },
            Kind::Recover(recover) => CommandKind::Recover {
                deployment: FromProto::from_proto(required(
                    "recover.deployment",
                    recover.deployment,
                )?)?,
                definition: FromProto::from_proto(required(
                    "recover.definition",
                    recover.definition,
                )?)?,
            },
            Kind::Start(t) => CommandKind::Start(target(t)?),
            Kind::Stop(t) => CommandKind::Stop(target(t)?),
            Kind::Restart(t) => CommandKind::Restart(target(t)?),
            Kind::Remove(t) => CommandKind::Remove(target(t)?),
            Kind::SyncRoute(t) => CommandKind::SyncRoute(target(t)?),
            Kind::SetShedPolicy(policy) => {
                CommandKind::SetShedPolicy(ShedPolicy::from_proto(policy)?)
            }
            Kind::ResetShedPolicy(pb::Empty {}) => CommandKind::ResetShedPolicy,
            Kind::ReleaseAllShed(pb::Empty {}) => CommandKind::ReleaseAllShed,
            Kind::PauseShedding(pause) => CommandKind::PauseShedding(pause.paused),
            Kind::UpdateAgent(update) => CommandKind::UpdateAgent(
                Version::parse_release(&update.version).map_err(|source| WireError::Invalid {
                    field: "update_agent.version",
                    source,
                })?,
            ),
            Kind::RunBackup(mut run) => CommandKind::RunBackup {
                definition: FromProto::from_proto(required(
                    "run_backup.definition",
                    run.definition.take(),
                )?)?,
                run: decode_run(run)?,
            },
            Kind::RestoreBackup(mut restore) => CommandKind::RestoreBackup {
                definition: FromProto::from_proto(required(
                    "restore_backup.definition",
                    restore.definition.take(),
                )?)?,
                restore: decode_restore(restore)?,
            },
            Kind::DeleteBackup(delete) => {
                CommandKind::DeleteBackup(DeleteBackup::from_proto(delete)?)
            }
        };
        Ok(Self {
            id: parse("command.command_id", &proto.command_id)?,
            deadline: at(proto.deadline),
            kind,
        })
    }
}

impl IntoProto<pb::Command> for Command {
    fn into_proto(self) -> pb::Command {
        use pb::command::Kind;
        let kind = match self.kind {
            CommandKind::Deploy {
                deployment,
                release,
                definition,
                registry_auth,
            } => Kind::Deploy(pb::Deploy {
                deployment: Some(deployment.into_proto()),
                release: Some(release.into_proto()),
                definition: Some(definition.into_proto()),
                registry_auth: registry_auth.map(IntoProto::into_proto),
            }),
            CommandKind::Recover {
                deployment,
                definition,
            } => Kind::Recover(pb::Recover {
                deployment: Some(deployment.into_proto()),
                definition: Some(definition.into_proto()),
            }),
            CommandKind::Start(d) => Kind::Start(encode_target(d)),
            CommandKind::Stop(d) => Kind::Stop(encode_target(d)),
            CommandKind::Restart(d) => Kind::Restart(encode_target(d)),
            CommandKind::Remove(d) => Kind::Remove(encode_target(d)),
            CommandKind::SyncRoute(d) => Kind::SyncRoute(encode_target(d)),
            CommandKind::SetShedPolicy(policy) => Kind::SetShedPolicy(policy.into_proto()),
            CommandKind::ResetShedPolicy => Kind::ResetShedPolicy(pb::Empty {}),
            CommandKind::ReleaseAllShed => Kind::ReleaseAllShed(pb::Empty {}),
            CommandKind::PauseShedding(paused) => Kind::PauseShedding(pb::PauseShedding { paused }),
            CommandKind::UpdateAgent(version) => Kind::UpdateAgent(pb::UpdateAgent {
                version: version.to_string(),
            }),
            CommandKind::RunBackup { run, definition } => {
                Kind::RunBackup(encode_run(run, definition.into_proto()))
            }
            CommandKind::RestoreBackup {
                restore,
                definition,
            } => Kind::RestoreBackup(encode_restore(restore, definition.into_proto())),
            CommandKind::DeleteBackup(delete) => Kind::DeleteBackup(delete.into_proto()),
        };
        pb::Command {
            command_id: self.id.to_string(),
            deadline: self.deadline.as_millis(),
            kind: Some(kind),
        }
    }
}

/// A read-only query (`Query`), answered by a [`Reply`] with its request id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Query {
    /// Correlates the reply.
    pub request_id: RequestId,
    /// What to read.
    pub kind: QueryKind,
}

/// What a [`Query`] reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueryKind {
    /// Metrics; replies [`ReplyResult::MetricSeries`].
    Metrics(MetricsQuery),
    /// Health of every monitored service; replies [`ReplyResult::Health`].
    Health,
    /// Shedding state; replies [`ReplyResult::ShedStatus`].
    Shedding,
}

impl FromProto<pb::Query> for Query {
    fn from_proto(proto: pb::Query) -> Result<Self, WireError> {
        use pb::query::Kind;
        let kind = match required("query.kind", proto.kind)? {
            Kind::Metrics(query) => QueryKind::Metrics(MetricsQuery::from_proto(query)?),
            Kind::Health(pb::Empty {}) => QueryKind::Health,
            Kind::Shedding(pb::Empty {}) => QueryKind::Shedding,
        };
        Ok(Self {
            request_id: parse("query.request_id", &proto.request_id)?,
            kind,
        })
    }
}

impl IntoProto<pb::Query> for Query {
    fn into_proto(self) -> pb::Query {
        use pb::query::Kind;
        let kind = match self.kind {
            QueryKind::Metrics(query) => Kind::Metrics(query.into_proto()),
            QueryKind::Health => Kind::Health(pb::Empty {}),
            QueryKind::Shedding => Kind::Shedding(pb::Empty {}),
        };
        pb::Query {
            request_id: self.request_id.to_string(),
            kind: Some(kind),
        }
    }
}

/// The answer to a [`Command`] or a [`Query`] (`Reply`).
#[derive(Debug)]
pub struct Reply {
    /// The command id or query request id being answered.
    pub request_id: RequestId,
    /// The outcome.
    pub result: ReplyResult,
}

/// The outcome carried by a [`Reply`].
#[derive(Debug)]
pub enum ReplyResult {
    /// Success without a payload.
    Ok,
    /// A deployment in its final state.
    Deployment(Deployment),
    /// The shedder state.
    ShedStatus(ShedStatus),
    /// The health of every monitored service.
    Health(Vec<ServiceHealth>),
    /// Metrics.
    MetricSeries(MetricSeries),
    /// A failure.
    ///
    /// Only [`AgentError::Invalid`], [`AgentError::NotDeployed`],
    /// [`AgentError::Unavailable`] and [`AgentError::Remote`] survive the wire;
    /// every other variant is decoded as [`AgentError::Remote`] with its message.
    Error(AgentError),
}

impl FromProto<pb::Reply> for Reply {
    fn from_proto(proto: pb::Reply) -> Result<Self, WireError> {
        use pb::reply::Result as R;
        let result = match required("reply.result", proto.result)? {
            R::Ok(pb::Empty {}) => ReplyResult::Ok,
            R::Deployment(deployment) => {
                ReplyResult::Deployment(FromProto::from_proto(deployment)?)
            }
            R::ShedStatus(status) => ReplyResult::ShedStatus(FromProto::from_proto(status)?),
            R::Health(report) => ReplyResult::Health(FromProto::from_proto(report)?),
            R::MetricSeries(series) => ReplyResult::MetricSeries(FromProto::from_proto(series)?),
            R::Error(error) => ReplyResult::Error(FromProto::from_proto(error)?),
        };
        Ok(Self {
            request_id: parse("reply.request_id", &proto.request_id)?,
            result,
        })
    }
}

impl IntoProto<pb::Reply> for Reply {
    fn into_proto(self) -> pb::Reply {
        use pb::reply::Result as R;
        let result = match self.result {
            ReplyResult::Ok => R::Ok(pb::Empty {}),
            ReplyResult::Deployment(deployment) => R::Deployment(deployment.into_proto()),
            ReplyResult::ShedStatus(status) => R::ShedStatus(status.into_proto()),
            ReplyResult::Health(health) => R::Health(health.into_proto()),
            ReplyResult::MetricSeries(series) => R::MetricSeries(series.into_proto()),
            ReplyResult::Error(error) => R::Error(error.into_proto()),
        };
        pb::Reply {
            request_id: self.request_id.to_string(),
            result: Some(result),
        }
    }
}

impl FromProto<pb::Error> for AgentError {
    fn from_proto(proto: pb::Error) -> Result<Self, WireError> {
        Ok(match pb::ErrorKind::try_from(proto.kind) {
            Ok(pb::ErrorKind::Invalid) => {
                let detail = required("error.invalid", proto.invalid)?;
                Self::Invalid(ValidationError::new(
                    detail.kind,
                    detail.value,
                    detail.reason,
                ))
            }
            Ok(pb::ErrorKind::NotDeployed) => Self::NotDeployed(proto.message),
            Ok(pb::ErrorKind::Unavailable) => Self::Unavailable(proto.message),
            Ok(pb::ErrorKind::Internal) => Self::Remote(proto.message),
            Ok(pb::ErrorKind::Unspecified) | Err(_) => {
                return Err(WireError::UnknownEnum {
                    field: "error.kind",
                    value: proto.kind,
                });
            }
        })
    }
}

impl IntoProto<pb::Error> for AgentError {
    /// Collapses every variant but `Invalid`, `NotDeployed` and `Unavailable` into
    /// `ERROR_KIND_INTERNAL` with its message.
    fn into_proto(self) -> pb::Error {
        let (kind, message, invalid) = match self {
            Self::Invalid(err) => {
                let message = err.to_string();
                let detail = pb::ValidationDetail {
                    kind: err.kind.into_owned(),
                    value: err.value,
                    reason: err.reason,
                };
                (pb::ErrorKind::Invalid, message, Some(detail))
            }
            Self::NotDeployed(service) => (pb::ErrorKind::NotDeployed, service, None),
            Self::Unavailable(message) => (pb::ErrorKind::Unavailable, message, None),
            Self::Remote(message) => (pb::ErrorKind::Internal, message, None),
            other => (pb::ErrorKind::Internal, other.to_string(), None),
        };
        pb::Error {
            kind: kind as i32,
            message,
            invalid,
        }
    }
}

// ---------------------------------------------------------------------------
// Outbox
// ---------------------------------------------------------------------------

impl FromProto<pb::Outbox> for OutboxEntry {
    fn from_proto(proto: pb::Outbox) -> Result<Self, WireError> {
        use pb::outbox::Entry;
        let payload = match required("outbox.entry", proto.entry)? {
            Entry::Event(event) => OutboxPayload::Monitor(FromProto::from_proto(event)?),
            Entry::Deployment(snapshot) => {
                OutboxPayload::Deployment(FromProto::from_proto(snapshot)?)
            }
            Entry::BackupJob(job) => OutboxPayload::BackupJob(FromProto::from_proto(job)?),
        };
        Ok(Self {
            seq: OutboxSeq::new(proto.seq),
            payload,
            created_at: at(proto.created_at),
        })
    }
}

impl IntoProto<pb::Outbox> for OutboxEntry {
    fn into_proto(self) -> pb::Outbox {
        use pb::outbox::Entry;
        let entry = match self.payload {
            OutboxPayload::Monitor(event) => Entry::Event(event.into_proto()),
            OutboxPayload::Deployment(snapshot) => Entry::Deployment(snapshot.into_proto()),
            OutboxPayload::BackupJob(job) => Entry::BackupJob(job.into_proto()),
        };
        pb::Outbox {
            seq: self.seq.get(),
            created_at: self.created_at.as_millis(),
            entry: Some(entry),
        }
    }
}

// ---------------------------------------------------------------------------
// Logs
// ---------------------------------------------------------------------------

enum_mapping! {
    /// [`LogStream`].
    decode_log_stream, encode_log_stream, pb::LogStream => LogStream {
        Stdout <=> LogStream::Stdout,
        Stderr <=> LogStream::Stderr,
    }
}

impl FromProto<pb::LogOptions> for LogOptions {
    fn from_proto(proto: pb::LogOptions) -> Result<Self, WireError> {
        Ok(Self {
            follow: proto.follow,
            tail: proto.tail,
            since: proto.since.map(at),
        })
    }
}

impl IntoProto<pb::LogOptions> for LogOptions {
    fn into_proto(self) -> pb::LogOptions {
        pb::LogOptions {
            follow: self.follow,
            tail: self.tail,
            since: self.since.map(Timestamp::as_millis),
        }
    }
}

impl FromProto<pb::LogLine> for LogLine {
    fn from_proto(proto: pb::LogLine) -> Result<Self, WireError> {
        Ok(Self {
            stream: decode_log_stream("log_line.stream", proto.stream)?,
            message: proto.message,
            at: proto.at.map(at),
        })
    }
}

impl IntoProto<pb::LogLine> for LogLine {
    fn into_proto(self) -> pb::LogLine {
        pb::LogLine {
            stream: encode_log_stream(self.stream),
            message: self.message,
            at: self.at.map(Timestamp::as_millis),
        }
    }
}

/// Starts streaming the output of a service's live container (`OpenLogs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OpenLogs {
    /// Chosen by the Control Plane, unique per session.
    pub stream_id: u64,
    /// The service, resolved from the agent's desired state.
    pub service_id: ServiceId,
    /// What to read.
    pub options: LogOptions,
}

impl FromProto<pb::OpenLogs> for OpenLogs {
    fn from_proto(proto: pb::OpenLogs) -> Result<Self, WireError> {
        Ok(Self {
            stream_id: proto.stream_id,
            service_id: parse("open_logs.service_id", &proto.service_id)?,
            options: LogOptions::from_proto(required("open_logs.options", proto.options)?)?,
        })
    }
}

impl IntoProto<pb::OpenLogs> for OpenLogs {
    fn into_proto(self) -> pb::OpenLogs {
        pb::OpenLogs {
            stream_id: self.stream_id,
            service_id: self.service_id.to_string(),
            options: Some(self.options.into_proto()),
        }
    }
}

/// Lines of a log stream (`LogChunk`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogChunk {
    /// The stream.
    pub stream_id: u64,
    /// Lines, in order.
    pub lines: Vec<LogLine>,
    /// Lines dropped right before this chunk because the stream lagged.
    pub dropped: u64,
}

impl FromProto<pb::LogChunk> for LogChunk {
    fn from_proto(proto: pb::LogChunk) -> Result<Self, WireError> {
        Ok(Self {
            stream_id: proto.stream_id,
            lines: decode_all(proto.lines)?,
            dropped: proto.dropped,
        })
    }
}

impl IntoProto<pb::LogChunk> for LogChunk {
    fn into_proto(self) -> pb::LogChunk {
        pb::LogChunk {
            stream_id: self.stream_id,
            lines: encode_all(self.lines),
            dropped: self.dropped,
        }
    }
}

/// A log stream ended (`LogEnd`).
#[derive(Debug)]
pub struct LogEnd {
    /// The stream.
    pub stream_id: u64,
    /// Why it failed, if it did.
    pub error: Option<AgentError>,
}

impl FromProto<pb::LogEnd> for LogEnd {
    fn from_proto(proto: pb::LogEnd) -> Result<Self, WireError> {
        Ok(Self {
            stream_id: proto.stream_id,
            error: proto.error.map(AgentError::from_proto).transpose()?,
        })
    }
}

impl IntoProto<pb::LogEnd> for LogEnd {
    fn into_proto(self) -> pb::LogEnd {
        pb::LogEnd {
            stream_id: self.stream_id,
            error: self.error.map(IntoProto::into_proto),
        }
    }
}
