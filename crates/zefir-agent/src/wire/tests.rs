#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::num::{NonZeroU16, NonZeroU32};
use std::time::Duration;

use prost::Message as _;
use zefir_domain::backup::{
    BackupJob, BackupKey, DatabaseAccess, DatabaseEngine, DatabaseIdent, DeleteBackup, JobKind,
    JobPhase, JobStatus, RestoreBackup, RunBackup, S3Access, S3Addressing, S3Location,
    SafetyBackup, SafetyTarget, StorageTarget, StoredObject,
};
use zefir_domain::monitor::{
    Aggregate, HealthState, HealthTransition, MetricSeries, MetricSubject, MetricsQuery,
    MonitorEvent, Resolution, Sample, SeriesPoint, ServiceRef,
};
use zefir_domain::ports::{LogLine, LogOptions, LogStream};
use zefir_domain::shedding::{
    ShedAction, ShedActionKind, ShedEntry, ShedPhase, ShedPolicy, ShedSnapshot,
};
use zefir_domain::{
    BackupDestinationId, BackupId, CommandId, DeployStrategy, DeployTrigger, Deployment,
    DeploymentEvent, DeploymentId, DeploymentSnapshot, DeploymentStatus, DesiredSecret,
    DesiredService, DesiredSnapshot, DesiredState, DomainId, EnvKey, EnvVars, Exposure, Hostname,
    ImageRef, NodeId, NodeName, OutboxEntry, OutboxPayload, OutboxSeq, ProbeSpec, Project,
    ProjectId, ProjectName, RegistryAuth, RegistryHost, Release, ReleaseId, SecretRef, SecretScope,
    SecretValue, Service, ServiceDomain, ServiceId, ServiceName, Tier, Timestamp, ValidationError,
    Volume,
};

use super::proto as pb;
use super::*;
use crate::AgentError;
use crate::monitor::ServiceHealth;
use crate::shedding::{PolicySource, ShedStatus};

/// A secret value that must never appear in `Debug` output.
const CANARY: &str = "zefir-canary-7d3f9a";

fn ts(millis: i64) -> Timestamp {
    Timestamp::from_millis(millis)
}

fn project() -> Project {
    Project {
        id: ProjectId::generate(),
        name: ProjectName::new("shop").unwrap(),
        display_name: None,
        internal_network: true,
        created_at: ts(1_700_000_000_000),
    }
}

fn service(project: &Project) -> Service {
    let mut probe = ProbeSpec::http("/healthz").unwrap();
    probe.port = NonZeroU16::new(9090);
    probe.healthy_threshold = NonZeroU32::new(2).unwrap();
    Service {
        id: ServiceId::generate(),
        project_id: project.id,
        name: ServiceName::new("api").unwrap(),
        image: ImageRef::new("ghcr.io/acme/api:1.2.3").unwrap(),
        tier: Tier::Expendable,
        exposure: Exposure::Public {
            port: NonZeroU16::new(8080).unwrap(),
        },
        env: [(EnvKey::new("RUST_LOG").unwrap(), "info".to_owned())]
            .into_iter()
            .collect::<EnvVars>(),
        secrets: vec![SecretRef {
            key: EnvKey::new("TOKEN").unwrap(),
        }],
        volumes: vec![
            Volume {
                source: "pgdata".parse().unwrap(),
                target: "/var/lib/data".parse().unwrap(),
                read_only: false,
            },
            Volume {
                source: "/etc/localtime".parse().unwrap(),
                target: "/etc/localtime".parse().unwrap(),
                read_only: true,
            },
        ],
        deploy_strategy: DeployStrategy::StopFirst,
        probe: Some(probe),
        migrate_cmd: Some(vec!["./migrate".to_owned(), "up".to_owned()]),
        command: Some(vec!["serve".to_owned(), "--port=8080".to_owned()]),
        stop_grace: Duration::from_millis(15_500),
        desired_state: DesiredState::Stopped,
        shed: true,
        placement: None,
        connection: None,
        created_at: ts(1_700_000_000_001),
        updated_at: ts(1_700_000_000_002),
    }
}

fn definition() -> PlainDefinition {
    let project = project();
    let service = service(&project);
    PlainDefinition {
        domains: vec![
            ServiceDomain {
                id: DomainId::generate(),
                service_id: service.id,
                hostname: Hostname::new("api.example.com").unwrap(),
                path: None,
                created_at: ts(3),
            },
            ServiceDomain {
                id: DomainId::generate(),
                service_id: service.id,
                hostname: Hostname::new("example.com").unwrap(),
                path: Some("/api".parse().unwrap()),
                created_at: ts(4),
            },
        ],
        secrets: vec![
            DesiredSecret {
                scope: SecretScope::Project(project.id),
                key: EnvKey::new("TOKEN").unwrap(),
                value: SecretValue::new(CANARY),
            },
            DesiredSecret {
                scope: SecretScope::Service(service.id),
                key: EnvKey::new("TOKEN").unwrap(),
                value: SecretValue::new(vec![0, 159, 146, 150, 255]),
            },
        ],
        project,
        service,
    }
}

fn service_ref() -> ServiceRef {
    ServiceRef {
        id: ServiceId::generate(),
        project: ProjectName::new("shop").unwrap(),
        name: ServiceName::new("worker").unwrap(),
    }
}

fn release() -> Release {
    Release {
        id: ReleaseId::generate(),
        service_id: ServiceId::generate(),
        image: ImageRef::new("ghcr.io/acme/api:1.2.3").unwrap(),
        digest: Some(ImageRef::new(format!("ghcr.io/acme/api@sha256:{}", "a".repeat(64))).unwrap()),
        created_at: ts(10),
        deployed_at: Some(ts(20)),
    }
}

fn deployment() -> Deployment {
    Deployment {
        id: DeploymentId::generate(),
        service_id: ServiceId::generate(),
        release_id: ReleaseId::generate(),
        node_id: None,
        rollout_id: None,
        status: DeploymentStatus::RollingBack,
        trigger: DeployTrigger::Webhook,
        started_at: ts(30),
        finished_at: Some(ts(40)),
        error: Some("probe failed".to_owned()),
    }
}

fn snapshot() -> DeploymentSnapshot {
    let deployment = deployment();
    let events = DeploymentStatus::ALL
        .into_iter()
        .enumerate()
        .map(|(i, status)| DeploymentEvent {
            deployment_id: deployment.id,
            status,
            message: format!("step {i}"),
            output: (status == DeploymentStatus::RollingBack).then(|| "line 1\nline 2".to_owned()),
            at: ts(i64::try_from(i).unwrap()),
        })
        .collect();
    DeploymentSnapshot {
        deployment,
        events,
        release: release(),
    }
}

fn monitor_events() -> Vec<MonitorEvent> {
    vec![
        MonitorEvent::HealthChanged {
            service: service_ref(),
            transition: HealthTransition {
                from: HealthState::Unknown,
                to: HealthState::Unhealthy,
                at: ts(1),
                reason: Some("connection refused".to_owned()),
            },
        },
        MonitorEvent::CrashLoopStarted {
            service: service_ref(),
            crashes: 5,
            window: Duration::from_mins(5),
            at: ts(2),
        },
        MonitorEvent::CrashLoopRecovered {
            service: service_ref(),
            at: ts(3),
        },
        MonitorEvent::DiskUsage {
            mount: "/".to_owned(),
            used_percent: 91.5,
            threshold: 90.0,
            raised: true,
            at: ts(4),
        },
        MonitorEvent::AutoRestarted {
            service: service_ref(),
            attempt: 2,
            error: Some("no such container".to_owned()),
            at: ts(5),
        },
        MonitorEvent::Shedding {
            active: false,
            services: vec![service_ref(), service_ref()],
            at: ts(6),
        },
    ]
}

fn sample(at: i64) -> Sample {
    Sample {
        at: ts(at),
        values: [("cpu_percent".to_owned(), 12.5), ("pids".to_owned(), 7.0)].into(),
    }
}

fn metrics() -> NodeMetrics {
    NodeMetrics {
        at: ts(100),
        host: Some(sample(99)),
        services: vec![(service_ref(), sample(98)), (service_ref(), sample(97))],
    }
}

fn series() -> MetricSeries {
    MetricSeries {
        subject: MetricSubject::Service(ServiceId::generate()),
        resolution: Resolution::Minute,
        points: vec![SeriesPoint {
            at: ts(60_000),
            values: BTreeMap::from([(
                "memory_percent".to_owned(),
                Aggregate {
                    min: 1.0,
                    max: 3.0,
                    avg: 2.0,
                    samples: 12,
                },
            )]),
        }],
    }
}

fn health() -> Vec<ServiceHealth> {
    vec![ServiceHealth {
        service: service_ref(),
        state: HealthState::Healthy,
        since: ts(7),
        last_checked: Some(ts(8)),
        last_error: Some("timeout".to_owned()),
        consecutive_failures: 1,
        restarts: 2,
        crash_looping: true,
    }]
}

fn shed_status() -> ShedStatus {
    let refs = vec![service_ref()];
    ShedStatus {
        policy: ShedPolicy::default(),
        source: PolicySource::Api,
        state: ShedSnapshot {
            phase: ShedPhase::SheddingT2,
            since: ts(1),
            last_transition: Some(ts(2)),
            last_action: Some(ShedAction {
                kind: ShedActionKind::Release,
                services: refs.clone(),
                at: ts(3),
            }),
            shed: vec![ShedEntry {
                service: service_ref(),
                tier: Tier::Normal,
                since: ts(4),
            }],
            restored: refs,
            pinned: vec![ServiceId::generate()],
            paused: true,
        },
    }
}

fn commands() -> Vec<Command> {
    let definition = definition();
    let definition_for_auth = definition.clone();
    let kinds = vec![
        CommandKind::Deploy {
            deployment: deployment(),
            release: release(),
            definition: definition.clone(),
            registry_auth: None,
        },
        CommandKind::Recover {
            deployment: deployment(),
            definition: definition.clone(),
        },
        CommandKind::Start(definition.clone()),
        CommandKind::Stop(definition.clone()),
        CommandKind::Restart(definition.clone()),
        CommandKind::Remove(definition.clone()),
        CommandKind::SyncRoute(definition),
        CommandKind::SetShedPolicy(ShedPolicy::default()),
        CommandKind::ResetShedPolicy,
        CommandKind::ReleaseAllShed,
        CommandKind::PauseShedding(true),
        CommandKind::UpdateAgent(zefir_domain::update::Version::new(0, 3, 0)),
        CommandKind::RunBackup {
            run: run_backup(),
            definition: definition_for_auth.clone(),
        },
        CommandKind::RestoreBackup {
            restore: RestoreBackup {
                id: BackupId::generate(),
                access: run_backup().access,
                object: stored_object("a/b.gz"),
                source: s3_target(),
                safety: Some(SafetyTarget {
                    id: BackupId::generate(),
                    key: BackupKey::new("a/safety.gz").unwrap(),
                }),
            },
            definition: definition_for_auth.clone(),
        },
        CommandKind::DeleteBackup(DeleteBackup {
            key: BackupKey::new("a/b.gz").unwrap(),
            target: StorageTarget::Local,
        }),
        CommandKind::Deploy {
            deployment: deployment(),
            release: release(),
            definition: definition_for_auth,
            registry_auth: Some(RegistryAuth {
                host: RegistryHost::new("ghcr.io").unwrap(),
                username: "acme-bot".to_owned(),
                password: SecretValue::new(CANARY),
            }),
        },
    ];
    kinds
        .into_iter()
        .map(|kind| Command {
            id: CommandId::generate(),
            deadline: ts(5_000),
            kind,
        })
        .collect()
}

fn s3_target() -> StorageTarget {
    StorageTarget::S3(S3Access {
        id: BackupDestinationId::generate(),
        location: S3Location {
            endpoint: "https://s3.example.com:9000".to_owned(),
            region: "auto".to_owned(),
            bucket: "backups".to_owned(),
            prefix: Some("zefir/prod".to_owned()),
            access_key_id: "AKID".to_owned(),
            addressing: S3Addressing::VirtualHost,
        },
        secret_key: SecretValue::new(CANARY),
    })
}

fn stored_object(key: &str) -> StoredObject {
    StoredObject {
        key: BackupKey::new(key).unwrap(),
        size: 42,
        sha256: "0f".repeat(32),
    }
}

fn run_backup() -> RunBackup {
    RunBackup {
        id: BackupId::generate(),
        access: DatabaseAccess {
            engine: DatabaseEngine::Mongodb,
            database: None,
            username: DatabaseIdent::new("admin").unwrap(),
            password_key: EnvKey::new("TOKEN").unwrap(),
        },
        key: BackupKey::new("a/b.gz").unwrap(),
        target: s3_target(),
        previous_size: Some(7),
    }
}

/// A job in every state, with and without the optional fields.
fn backup_jobs() -> Vec<BackupJob> {
    let queued = BackupJob::queued(
        BackupId::generate(),
        ServiceId::generate(),
        JobKind::Backup,
        ts(1),
    );
    let mut jobs = vec![queued.clone()];
    for phase in JobPhase::ALL {
        let mut running = queued.clone();
        running.kind = JobKind::Restore;
        running.enter(phase, ts(2));
        jobs.push(running);
    }
    let mut succeeded = queued.clone();
    succeeded.enter(JobPhase::Dumping, ts(2));
    succeeded.object = Some(stored_object("a/b.gz"));
    succeeded.succeed(ts(3));
    jobs.push(succeeded);
    let mut failed = queued;
    failed.safety = Some(SafetyBackup {
        id: BackupId::generate(),
        object: stored_object("a/safety.gz"),
    });
    failed.fail("no space", ts(3));
    assert_eq!(failed.status, JobStatus::Failed);
    jobs.push(failed);
    jobs
}

/// Encodes `value`, serializes and parses the bytes, and decodes it again.
fn through_the_wire<T, P>(value: T) -> T
where
    T: IntoProto<P> + FromProto<P>,
    P: prost::Message + Default,
{
    let bytes = value.into_proto().encode_to_vec();
    T::from_proto(P::decode(bytes.as_slice()).unwrap()).unwrap()
}

#[allow(clippy::needless_pass_by_value)] // Mirrors `assert_debug_round_trip`.
fn assert_round_trip<T, P>(value: T)
where
    T: IntoProto<P> + FromProto<P> + Clone + PartialEq + Debug,
    P: prost::Message + Default,
{
    assert_eq!(through_the_wire(value.clone()), value);
}

/// For types without `PartialEq` (they hold an [`AgentError`]).
fn assert_debug_round_trip<T, P>(value: T)
where
    T: IntoProto<P> + FromProto<P> + Debug,
    P: prost::Message + Default,
{
    let expected = format!("{value:?}");
    assert_eq!(format!("{:?}", through_the_wire(value)), expected);
}

/// What an agent older than path domains decodes: field 5 is unknown to it, so
/// it must not find a path domain anywhere else.
#[test]
fn an_older_agent_sees_no_domain_for_a_path() {
    #[derive(Clone, PartialEq, prost::Message)]
    struct OldDefinition {
        #[prost(message, repeated, tag = "3")]
        domains: Vec<OldDomain>,
    }
    #[derive(Clone, PartialEq, prost::Message)]
    struct OldDomain {
        #[prost(string, tag = "3")]
        hostname: String,
    }
    let bytes = definition().into_proto().encode_to_vec();
    let old = OldDefinition::decode(bytes.as_slice()).unwrap();
    let hosts: Vec<_> = old.domains.iter().map(|d| d.hostname.as_str()).collect();
    assert_eq!(hosts, ["api.example.com"]);
}

#[test]
fn service_definitions_round_trip() {
    assert_round_trip::<_, pb::ServiceDefinition>(definition());

    let mut minimal = definition();
    minimal.service.exposure = Exposure::Internal;
    minimal.service.probe = Some(ProbeSpec::tcp());
    minimal.service.migrate_cmd = Some(Vec::new());
    minimal.domains.clear();
    minimal.secrets.clear();
    minimal.service.volumes.clear();
    assert_round_trip::<_, pb::ServiceDefinition>(minimal.clone());
    minimal.service.probe = None;
    minimal.service.migrate_cmd = None;
    assert_round_trip::<_, pb::ServiceDefinition>(minimal);
}

#[test]
fn secret_values_survive_the_wire_byte_for_byte() {
    let decoded = through_the_wire::<_, pb::ServiceDefinition>(definition());
    assert_eq!(decoded.secrets[0].value.expose(), CANARY.as_bytes());
    assert_eq!(decoded.secrets[1].value.expose(), &[0, 159, 146, 150, 255]);
}

#[test]
fn desired_snapshots_round_trip() {
    for complete in [true, false] {
        let snapshot = DesiredSnapshot {
            services: vec![definition().into_desired(42), definition().into_desired(-1)],
            complete,
        };
        assert_round_trip::<_, pb::DesiredSnapshot>(snapshot);
    }
    let desired: DesiredService = definition().into_desired(7);
    assert_eq!(desired.spec.revision, 7);
    assert_eq!(
        PlainDefinition::from(desired.clone()).into_desired(7),
        desired
    );
}

#[test]
fn deployments_releases_and_snapshots_round_trip() {
    assert_round_trip::<_, pb::DeploymentSnapshot>(snapshot());
    let mut running = deployment();
    running.finished_at = None;
    running.error = None;
    for trigger in DeployTrigger::ALL {
        running.trigger = trigger;
        assert_round_trip::<_, pb::Deployment>(running.clone());
    }
    let mut fresh = release();
    fresh.digest = None;
    fresh.deployed_at = None;
    assert_round_trip::<_, pb::Release>(fresh);
}

#[test]
fn monitor_events_round_trip() {
    for event in monitor_events() {
        assert_round_trip::<_, pb::MonitorEvent>(event);
    }
}

#[test]
fn metrics_round_trip() {
    assert_round_trip::<_, pb::Metrics>(metrics());
    assert_round_trip::<_, pb::Metrics>(NodeMetrics {
        at: ts(1),
        host: None,
        services: Vec::new(),
    });
    assert_round_trip::<_, pb::MetricSeries>(series());
    for resolution in [None, Some(Resolution::Raw), Some(Resolution::Minute)] {
        for subject in [
            MetricSubject::Host,
            MetricSubject::Service(ServiceId::generate()),
        ] {
            assert_round_trip::<_, pb::MetricsQuery>(MetricsQuery {
                subject,
                from: ts(-5),
                to: ts(5),
                resolution,
            });
        }
    }
}

#[test]
fn node_metrics_drop_and_restore_the_node_name() {
    let node = NodeName::new("edge-1").unwrap();
    let snapshot = metrics().into_snapshot(node.clone());
    assert_eq!(snapshot.node, node);
    assert_eq!(
        NodeMetrics::from(snapshot.clone()).into_snapshot(node),
        snapshot
    );
}

#[test]
fn health_and_shedding_round_trip() {
    assert_round_trip::<_, pb::HealthReport>(health());
    assert_round_trip::<_, pb::HealthReport>(Vec::new());
    assert_round_trip::<_, pb::ShedStatus>(shed_status());
    let mut initial = shed_status();
    initial.source = PolicySource::Config;
    initial.state = ShedSnapshot::initial(ts(9));
    assert_round_trip::<_, pb::ShedStatus>(initial);
}

#[test]
fn commands_round_trip() {
    let commands = commands();
    // Every kind, plus a deploy carrying a registry credential.
    assert_eq!(commands.len(), 16, "every command kind is covered");
    for command in commands {
        assert_round_trip::<_, pb::Command>(command.clone());
        let back = Command::try_from(pb::Command::from(command.clone())).unwrap();
        assert_eq!(back, command);
    }
}

#[test]
fn update_agent_carries_only_a_strict_release_version() {
    for bad in [
        "",
        "v0.3.0",
        "0.3.0-rc.1",
        "0.3.0; reboot",
        "../0.3.0",
        "0.3",
    ] {
        let command = pb::Command {
            command_id: CommandId::generate().to_string(),
            deadline: 0,
            kind: Some(pb::command::Kind::UpdateAgent(pb::UpdateAgent {
                version: bad.to_owned(),
            })),
        };
        assert!(
            Command::try_from(command).is_err(),
            "{bad:?} must be refused"
        );
    }
}

#[test]
fn hello_and_welcome_of_older_peers_decode() {
    // An older agent sends no capabilities; an older Control Plane no version.
    let hello = Hello::from_proto(pb::Hello {
        agent_version: "0.1.0".to_owned(),
        desired_revisions: Vec::new(),
        outbox_head: 0,
        capabilities: Vec::new(),
    })
    .unwrap();
    assert_eq!(hello.capabilities, Vec::<String>::new());
    let welcome = Welcome::from_proto(pb::Welcome {
        node_id: NodeId::generate().to_string(),
        server_time: 1,
        control_version: String::new(),
    })
    .unwrap();
    assert_eq!(welcome.control_version, None);
}

#[test]
fn queries_round_trip() {
    let query = MetricsQuery {
        subject: MetricSubject::Host,
        from: ts(0),
        to: ts(1),
        resolution: None,
    };
    for kind in [
        QueryKind::Metrics(query),
        QueryKind::Health,
        QueryKind::Shedding,
    ] {
        assert_round_trip::<_, pb::Query>(Query {
            request_id: RequestId::generate(),
            kind,
        });
    }
}

#[test]
fn replies_round_trip() {
    let results = vec![
        ReplyResult::Ok,
        ReplyResult::Deployment(deployment()),
        ReplyResult::ShedStatus(shed_status()),
        ReplyResult::Health(health()),
        ReplyResult::MetricSeries(series()),
        ReplyResult::Error(AgentError::Unavailable("monitoring is off".to_owned())),
    ];
    let command = CommandId::generate();
    for result in results {
        assert_debug_round_trip::<_, pb::Reply>(Reply {
            request_id: command.into(),
            result,
        });
    }
}

#[test]
fn errors_keep_their_category_and_message() {
    let invalid = ValidationError::new("service name", "Bad_Name", "must be lowercase");
    let decoded = through_the_wire::<_, pb::Error>(AgentError::Invalid(invalid.clone()));
    assert!(
        matches!(&decoded, AgentError::Invalid(e) if *e == invalid),
        "{decoded:?}"
    );
    assert_eq!(decoded.to_string(), invalid.to_string());

    let decoded = through_the_wire::<_, pb::Error>(AgentError::NotDeployed("api".to_owned()));
    assert!(matches!(&decoded, AgentError::NotDeployed(s) if s == "api"));

    let decoded = through_the_wire::<_, pb::Error>(AgentError::Unavailable("busy".to_owned()));
    assert!(matches!(&decoded, AgentError::Unavailable(s) if s == "busy"));

    let decoded = through_the_wire::<_, pb::Error>(AgentError::Remote("boom".to_owned()));
    assert!(matches!(&decoded, AgentError::Remote(s) if s == "boom"));
}

#[test]
fn other_errors_collapse_to_remote_with_their_message() {
    let step = AgentError::Step("migration exited with 1".to_owned());
    let message = step.to_string();
    let proto: pb::Error = step.into_proto();
    assert_eq!(proto.kind, pb::ErrorKind::Internal as i32);
    let decoded = AgentError::from_proto(proto).unwrap();
    assert!(matches!(&decoded, AgentError::Remote(s) if *s == message));
}

#[test]
fn outbox_entries_round_trip() {
    let mut payloads: Vec<_> = monitor_events()
        .into_iter()
        .map(OutboxPayload::Monitor)
        .collect();
    payloads.push(OutboxPayload::Deployment(snapshot()));
    payloads.extend(backup_jobs().into_iter().map(OutboxPayload::BackupJob));
    for (seq, payload) in (1..).zip(payloads) {
        assert_round_trip::<_, pb::Outbox>(OutboxEntry {
            seq: OutboxSeq::new(seq),
            payload,
            created_at: ts(77),
        });
    }
}

#[test]
fn logs_round_trip() {
    for options in [
        LogOptions::default(),
        LogOptions {
            follow: true,
            tail: Some(100),
            since: Some(ts(12)),
        },
    ] {
        assert_round_trip::<_, pb::OpenLogs>(OpenLogs {
            stream_id: 3,
            service_id: ServiceId::generate(),
            options,
        });
    }
    let chunk = LogChunk {
        stream_id: 3,
        lines: vec![
            LogLine {
                stream: LogStream::Stdout,
                message: "ready".to_owned(),
                at: Some(ts(1)),
            },
            LogLine {
                stream: LogStream::Stderr,
                message: String::new(),
                at: None,
            },
        ],
        dropped: 17,
    };
    assert_round_trip::<_, pb::LogChunk>(chunk);
    for error in [None, Some(AgentError::NotDeployed("api".to_owned()))] {
        assert_debug_round_trip::<_, pb::LogEnd>(LogEnd {
            stream_id: 3,
            error,
        });
    }
}

#[test]
fn session_envelopes_round_trip() {
    let hello = Hello {
        agent_version: "0.6.0".to_owned(),
        desired_revisions: vec![(ServiceId::generate(), 1), (ServiceId::generate(), 2)],
        outbox_head: OutboxSeq::new(9),
        capabilities: vec!["self-update".to_owned()],
    };
    let agent_messages = vec![
        AgentMessage::Hello(hello),
        AgentMessage::Heartbeat { at: ts(5) },
        AgentMessage::Metrics(metrics()),
        AgentMessage::Outbox(OutboxEntry {
            seq: OutboxSeq::new(1),
            payload: OutboxPayload::Deployment(snapshot()),
            created_at: ts(2),
        }),
        AgentMessage::Reply(Reply {
            request_id: RequestId::generate(),
            result: ReplyResult::Ok,
        }),
        AgentMessage::LogChunk(LogChunk {
            stream_id: 1,
            lines: Vec::new(),
            dropped: 0,
        }),
        AgentMessage::LogEnd(LogEnd {
            stream_id: 1,
            error: None,
        }),
    ];
    for message in agent_messages {
        let expected = format!("{message:?}");
        let bytes = pb::AgentMessage::from(message).encode_to_vec();
        let decoded =
            AgentMessage::try_from(pb::AgentMessage::decode(bytes.as_slice()).unwrap()).unwrap();
        assert_eq!(format!("{decoded:?}"), expected);
    }

    let mut control_messages = vec![
        ControlMessage::Welcome(Welcome {
            node_id: NodeId::generate(),
            server_time: ts(1),
            control_version: Some(zefir_domain::update::Version::new(0, 3, 0)),
        }),
        ControlMessage::Welcome(Welcome {
            node_id: NodeId::generate(),
            server_time: ts(1),
            control_version: None,
        }),
        ControlMessage::Ack {
            up_to: OutboxSeq::new(41),
        },
        ControlMessage::DesiredSnapshot(DesiredSnapshot {
            services: vec![definition().into_desired(3)],
            complete: true,
        }),
        ControlMessage::Query(Query {
            request_id: RequestId::generate(),
            kind: QueryKind::Health,
        }),
        ControlMessage::OpenLogs(OpenLogs {
            stream_id: 2,
            service_id: ServiceId::generate(),
            options: LogOptions::default(),
        }),
        ControlMessage::CloseLogs { stream_id: 2 },
    ];
    control_messages.extend(commands().into_iter().map(ControlMessage::Command));
    for message in control_messages {
        let bytes = pb::ControlMessage::from(message.clone()).encode_to_vec();
        let decoded =
            ControlMessage::try_from(pb::ControlMessage::decode(bytes.as_slice()).unwrap())
                .unwrap();
        assert_eq!(decoded, message);
    }
}

#[test]
fn request_ids_parse_and_follow_command_ids() {
    let command = CommandId::generate();
    let id = RequestId::from(command);
    assert_eq!(id.to_string(), command.to_string());
    assert_eq!(id.to_string().parse::<RequestId>().unwrap(), id);
    assert_eq!("nope".parse::<RequestId>().unwrap_err().kind, "request id");
}

#[test]
fn command_kinds_have_stable_names() {
    let names: Vec<_> = commands().iter().map(|c| c.kind.name()).collect();
    assert_eq!(
        names,
        [
            "deploy",
            "recover",
            "start",
            "stop",
            "restart",
            "remove",
            "sync_route",
            "set_shed_policy",
            "reset_shed_policy",
            "release_all_shed",
            "pause_shedding",
            "update_agent",
            "run_backup",
            "restore_backup",
            "delete_backup",
            "deploy",
        ]
    );
}

#[test]
fn registry_credentials_round_trip_and_are_validated() {
    let command = commands().pop().unwrap();
    let CommandKind::Deploy { registry_auth, .. } = &command.kind else {
        panic!("the last command is a deploy with a registry credential");
    };
    let expected = registry_auth.clone().unwrap();
    let proto: pb::Command = command.clone().into_proto();
    let decoded = Command::from_proto(proto.clone()).unwrap();
    assert_eq!(decoded, command);

    let with_auth = |auth: pb::RegistryAuth| {
        let mut proto = proto.clone();
        let Some(pb::command::Kind::Deploy(deploy)) = &mut proto.kind else {
            unreachable!()
        };
        deploy.registry_auth = Some(auth);
        Command::from_proto(proto)
    };
    let good = pb::RegistryAuth {
        host: "HTTPS://GHCR.IO/".to_owned(),
        username: expected.username.clone(),
        password: expected.password.expose().to_vec(),
    };
    // The host is normalized on decode.
    let normalized = with_auth(good.clone()).unwrap();
    assert_eq!(normalized, command);
    for bad in [
        pb::RegistryAuth {
            host: "not a host".to_owned(),
            ..good.clone()
        },
        pb::RegistryAuth {
            username: String::new(),
            ..good.clone()
        },
        pb::RegistryAuth {
            password: Vec::new(),
            ..good.clone()
        },
    ] {
        let err = with_auth(bad).unwrap_err().to_string();
        assert!(err.contains("registry_auth"), "{err}");
        assert!(!err.contains(CANARY), "{err}");
    }
}

#[test]
fn backup_commands_are_validated_on_decode() {
    let command = |kind| Command {
        id: CommandId::generate(),
        deadline: ts(1),
        kind,
    };
    let encoded = || -> pb::RunBackup {
        let proto: pb::Command = command(CommandKind::RunBackup {
            run: run_backup(),
            definition: definition(),
        })
        .into_proto();
        let Some(pb::command::Kind::RunBackup(run)) = proto.kind else {
            unreachable!()
        };
        run
    };
    let decode = |run: pb::RunBackup| {
        Command::from_proto(pb::Command {
            command_id: CommandId::generate().to_string(),
            deadline: 1,
            kind: Some(pb::command::Kind::RunBackup(run)),
        })
    };
    decode(encoded()).unwrap();
    let access = |change: fn(&mut pb::S3Access)| {
        let mut run = encoded();
        let target = run.target.as_mut().unwrap();
        let Some(pb::storage_target::Kind::S3(access)) = &mut target.kind else {
            unreachable!()
        };
        change(access);
        run
    };
    let changed = |change: fn(&mut pb::RunBackup)| {
        let mut run = encoded();
        change(&mut run);
        run
    };
    for (bad, field) in [
        (
            access(|a| a.endpoint = "http://s3.example.com".into()),
            "s3_access",
        ),
        (access(|a| a.secret_key.clear()), "s3_access.secret_key"),
        (access(|a| a.addressing = 0), "s3_access.addressing"),
        (
            changed(|r| r.key = "../etc/passwd".into()),
            "run_backup.key",
        ),
        (changed(|r| r.definition = None), "run_backup.definition"),
        (changed(|r| r.target = None), "run_backup.target"),
        (
            changed(|r| r.access.as_mut().unwrap().database = Some("--all".into())),
            "database_access.database",
        ),
        (
            changed(|r| r.access.as_mut().unwrap().engine = 99),
            "database_access.engine",
        ),
    ] {
        let err = decode(bad).unwrap_err().to_string();
        assert!(err.contains(field), "{field}: {err}");
        assert!(!err.contains(CANARY), "{err}");
    }
}

// ---------------------------------------------------------------------------
// Invalid messages
// ---------------------------------------------------------------------------

fn proto_definition() -> pb::ServiceDefinition {
    definition().into_proto()
}

fn decode_definition(proto: pb::ServiceDefinition) -> Result<PlainDefinition, WireError> {
    PlainDefinition::from_proto(proto)
}

#[test]
fn missing_required_fields_are_rejected() {
    let mut proto = proto_definition();
    proto.project = None;
    assert_eq!(
        decode_definition(proto).unwrap_err(),
        WireError::Missing("definition.project")
    );

    let mut proto = proto_definition();
    proto.service.as_mut().unwrap().exposure = Some(pb::Exposure { kind: None });
    assert_eq!(
        decode_definition(proto).unwrap_err(),
        WireError::Missing("exposure.kind")
    );

    let mut proto = proto_definition();
    proto.service.as_mut().unwrap().volumes[0].source = None;
    assert_eq!(
        decode_definition(proto).unwrap_err(),
        WireError::Missing("volume.source")
    );

    let mut proto = proto_definition();
    proto.secrets[0].scope = None;
    assert_eq!(
        decode_definition(proto).unwrap_err(),
        WireError::Missing("secret.scope")
    );

    assert_eq!(
        ControlMessage::try_from(pb::ControlMessage { message: None }).unwrap_err(),
        WireError::Missing("control_message.message")
    );
    assert_eq!(
        AgentMessage::try_from(pb::AgentMessage { message: None }).unwrap_err(),
        WireError::Missing("agent_message.message")
    );

    let mut command: pb::Command = commands().remove(0).into_proto();
    command.kind = None;
    assert_eq!(
        Command::try_from(command).unwrap_err(),
        WireError::Missing("command.kind")
    );

    let mut snapshot: pb::DeploymentSnapshot = snapshot().into_proto();
    snapshot.release = None;
    assert_eq!(
        DeploymentSnapshot::from_proto(snapshot).unwrap_err(),
        WireError::Missing("snapshot.release")
    );

    let invalid_without_detail = pb::Error {
        kind: pb::ErrorKind::Invalid as i32,
        message: "bad".to_owned(),
        invalid: None,
    };
    assert_eq!(
        AgentError::from_proto(invalid_without_detail).unwrap_err(),
        WireError::Missing("error.invalid")
    );
}

#[test]
fn invalid_volumes_are_rejected() {
    let mut proto = proto_definition();
    proto.service.as_mut().unwrap().volumes[0].source =
        Some(pb::volume::Source::HostPath("relative/path".to_owned()));
    assert!(matches!(
        decode_definition(proto).unwrap_err(),
        WireError::Invalid {
            field: "volume.host_path",
            ..
        }
    ));

    let mut proto = proto_definition();
    proto.service.as_mut().unwrap().volumes[0].source =
        Some(pb::volume::Source::Name("/srv".to_owned()));
    assert!(matches!(
        decode_definition(proto).unwrap_err(),
        WireError::Invalid {
            field: "volume.name",
            ..
        }
    ));

    let mut proto = proto_definition();
    proto.service.as_mut().unwrap().volumes[0].target = "/".to_owned();
    assert!(matches!(
        decode_definition(proto).unwrap_err(),
        WireError::Invalid {
            field: "volume.target",
            ..
        }
    ));
}

#[test]
fn a_service_without_volumes_decodes_with_none() {
    // A Control Plane that predates volumes never sets field 16.
    let mut proto = proto_definition();
    proto.service.as_mut().unwrap().volumes.clear();
    assert_eq!(
        decode_definition(proto).unwrap().service.volumes,
        Vec::new()
    );
}

#[test]
fn an_unspecified_deploy_strategy_is_blue_green() {
    // A Control Plane that predates deploy strategies never sets field 17.
    let mut proto = proto_definition();
    proto.service.as_mut().unwrap().deploy_strategy = 0;
    assert_eq!(
        decode_definition(proto).unwrap().service.deploy_strategy,
        DeployStrategy::BlueGreen
    );
    let mut proto = proto_definition();
    proto.service.as_mut().unwrap().deploy_strategy = 99;
    assert_eq!(
        decode_definition(proto).unwrap_err(),
        WireError::UnknownEnum {
            field: "service.deploy_strategy",
            value: 99
        }
    );
}

#[test]
fn unspecified_and_unknown_enum_values_are_rejected() {
    for value in [0, 99] {
        let mut proto = proto_definition();
        proto.service.as_mut().unwrap().tier = value;
        assert_eq!(
            decode_definition(proto).unwrap_err(),
            WireError::UnknownEnum {
                field: "service.tier",
                value
            }
        );

        let mut proto: pb::Deployment = deployment().into_proto();
        proto.status = value;
        assert_eq!(
            Deployment::from_proto(proto).unwrap_err(),
            WireError::UnknownEnum {
                field: "deployment.status",
                value
            }
        );

        let error = pb::Error {
            kind: value,
            ..pb::Error::default()
        };
        assert_eq!(
            AgentError::from_proto(error).unwrap_err(),
            WireError::UnknownEnum {
                field: "error.kind",
                value
            }
        );
    }

    let mut query: pb::MetricsQuery = MetricsQuery {
        subject: MetricSubject::Host,
        from: ts(0),
        to: ts(1),
        resolution: None,
    }
    .into_proto();
    query.resolution = Some(0);
    assert!(matches!(
        MetricsQuery::from_proto(query).unwrap_err(),
        WireError::UnknownEnum {
            field: "query.resolution",
            ..
        }
    ));
}

#[test]
fn invalid_identifiers_and_names_are_rejected() {
    type Corrupt = fn(&mut pb::ServiceDefinition);
    let cases: [(&str, Corrupt); 8] = [
        ("project.id", |p| {
            p.project.as_mut().unwrap().id = "not-a-uuid".to_owned();
        }),
        ("service.name", |p| {
            p.service.as_mut().unwrap().name = "Not A Name".to_owned();
        }),
        ("service.image", |p| {
            p.service.as_mut().unwrap().image = "has space".to_owned();
        }),
        ("service.env", |p| {
            p.service
                .as_mut()
                .unwrap()
                .env
                .insert("1BAD".to_owned(), "x".to_owned());
        }),
        ("domain.hostname", |p| {
            p.domains[0].hostname = "localhost".to_owned();
        }),
        ("path_domain.path", |p| {
            p.path_domains[0].path = "/a*".to_owned();
        }),
        // Never the whole host.
        ("path_domain.path", |p| {
            p.path_domains[0].path.clear();
        }),
        ("secret.key", |p| p.secrets[0].key = "BAD-KEY".to_owned()),
    ];
    for (field, corrupt) in cases {
        let mut proto = proto_definition();
        corrupt(&mut proto);
        match decode_definition(proto).unwrap_err() {
            WireError::Invalid { field: got, .. } => assert_eq!(got, field),
            other => panic!("{field}: unexpected {other:?}"),
        }
    }

    let mut command: pb::Command = commands().remove(2).into_proto();
    command.command_id = String::new();
    let err = Command::try_from(command).unwrap_err();
    assert!(
        matches!(&err, WireError::Invalid { field: "command.command_id", source } if source.kind == "command id"),
        "{err:?}"
    );
}

#[test]
fn out_of_range_numbers_are_rejected() {
    for port in [0, 65_536] {
        let mut proto = proto_definition();
        proto.service.as_mut().unwrap().exposure = Some(pb::Exposure {
            kind: Some(pb::exposure::Kind::PublicPort(port)),
        });
        assert_eq!(
            decode_definition(proto).unwrap_err(),
            WireError::OutOfRange {
                field: "exposure.public_port",
                value: u64::from(port),
                expected: "1-65535"
            }
        );
    }

    let mut proto = proto_definition();
    let probe = proto.service.as_mut().unwrap().probe.as_mut().unwrap();
    probe.unhealthy_threshold = 0;
    assert!(matches!(
        decode_definition(proto).unwrap_err(),
        WireError::OutOfRange {
            field: "probe.unhealthy_threshold",
            ..
        }
    ));
}

#[test]
fn wire_errors_name_the_field() {
    let err = WireError::OutOfRange {
        field: "probe.port",
        value: 0,
        expected: "1-65535",
    };
    assert_eq!(
        err.to_string(),
        "field `probe.port`: 0 is out of range (1-65535)"
    );
    assert_eq!(
        WireError::Missing("x").to_string(),
        "missing required field `x`"
    );
}

// ---------------------------------------------------------------------------
// Secrets never leak through `Debug`
// ---------------------------------------------------------------------------

/// `printed` contains neither the canary nor its bytes as a list of numbers.
fn assert_no_canary(printed: &str) {
    let as_bytes = format!("{:?}", CANARY.as_bytes());
    let bytes = as_bytes.trim_start_matches('[').trim_end_matches(']');
    assert!(!printed.contains(CANARY), "{printed}");
    assert!(!printed.contains(bytes), "{printed}");
    assert!(!printed.contains(&bytes[..12]), "{printed}");
}

#[test]
fn debug_of_decoded_commands_never_shows_secrets() {
    for command in commands() {
        let bytes = pb::ControlMessage::from(ControlMessage::Command(command)).encode_to_vec();
        let proto = pb::ControlMessage::decode(bytes.as_slice()).unwrap();
        assert_no_canary(&format!("{proto:?}"));
        assert_no_canary(&format!("{proto:#?}"));
        let decoded = ControlMessage::try_from(proto).unwrap();
        assert_no_canary(&format!("{decoded:?}"));
        assert_no_canary(&format!("{decoded:#?}"));
    }
}

#[test]
fn debug_of_decoded_snapshots_never_shows_secrets() {
    let snapshot = DesiredSnapshot {
        services: vec![definition().into_desired(1)],
        complete: false,
    };
    let bytes = pb::ControlMessage::from(ControlMessage::DesiredSnapshot(snapshot)).encode_to_vec();
    let proto = pb::ControlMessage::decode(bytes.as_slice()).unwrap();
    assert_no_canary(&format!("{proto:?}"));
    let decoded = ControlMessage::try_from(proto).unwrap();
    let printed = format!("{decoded:?}");
    assert_no_canary(&printed);
    assert!(printed.contains("SecretValue(<redacted>)"), "{printed}");
    assert!(printed.contains("TOKEN"), "{printed}");
}
