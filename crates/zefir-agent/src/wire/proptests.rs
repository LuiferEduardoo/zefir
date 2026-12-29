//! Property tests: arbitrary values survive encode → bytes → decode unchanged.
#![allow(clippy::unwrap_used)]

use std::num::{NonZeroU16, NonZeroU32};
use std::time::Duration;

use proptest::collection::{btree_map, vec};
use proptest::option;
use proptest::prelude::*;
use prost::Message as _;
use uuid::Uuid;
use zefir_domain::monitor::{HealthState, HealthTransition, MonitorEvent, ServiceRef};
use zefir_domain::{
    DeployStrategy, DeployTrigger, Deployment, DeploymentEvent, DeploymentId, DeploymentSnapshot,
    DeploymentStatus, DesiredSecret, DesiredSnapshot, DesiredState, DomainId, EnvKey, Exposure,
    Hostname, ImageRef, ProbeKind, ProbeSpec, Project, ProjectId, ProjectName, Release, ReleaseId,
    SecretRef, SecretScope, SecretValue, Service, ServiceDomain, ServiceId, ServiceName, Tier,
    Timestamp, Volume, VolumeSource,
};

use super::proto as pb;
use super::{FromProto, IntoProto, PlainDefinition};

fn uuid() -> impl Strategy<Value = Uuid> {
    any::<u128>().prop_map(Uuid::from_u128)
}

fn timestamp() -> impl Strategy<Value = Timestamp> {
    any::<i64>().prop_map(Timestamp::from_millis)
}

fn duration() -> impl Strategy<Value = Duration> {
    any::<u64>().prop_map(Duration::from_millis)
}

fn percent() -> impl Strategy<Value = f64> {
    -1.0e9_f64..1.0e9
}

fn project_name() -> impl Strategy<Value = ProjectName> {
    "[a-z][a-z0-9]{0,15}".prop_map(|s| ProjectName::new(s).unwrap())
}

fn service_name() -> impl Strategy<Value = ServiceName> {
    "[a-z][a-z0-9]{0,15}".prop_map(|s| ServiceName::new(s).unwrap())
}

fn env_key() -> impl Strategy<Value = EnvKey> {
    "[A-Za-z_][A-Za-z0-9_]{0,20}".prop_map(|s| EnvKey::new(s).unwrap())
}

fn image() -> impl Strategy<Value = ImageRef> {
    "[a-z]{1,8}(\\.[a-z]{2,4})?/[a-z0-9]{1,8}(:[a-z0-9.]{1,8})?"
        .prop_map(|s| ImageRef::new(s).unwrap())
}

fn hostname() -> impl Strategy<Value = Hostname> {
    "[a-z][a-z0-9]{0,8}(\\.[a-z][a-z0-9]{0,8}){1,3}".prop_map(|s| Hostname::new(s).unwrap())
}

fn project() -> impl Strategy<Value = Project> {
    (uuid(), project_name(), any::<bool>(), timestamp()).prop_map(
        |(id, name, internal_network, created_at)| Project {
            id: ProjectId::from_uuid(id),
            name,
            display_name: None,
            internal_network,
            created_at,
        },
    )
}

fn port() -> impl Strategy<Value = NonZeroU16> {
    (1_u16..).prop_map(|p| NonZeroU16::new(p).unwrap())
}

fn threshold() -> impl Strategy<Value = NonZeroU32> {
    (1_u32..).prop_map(|t| NonZeroU32::new(t).unwrap())
}

fn probe() -> impl Strategy<Value = ProbeSpec> {
    let kind = prop_oneof![
        Just(ProbeKind::Tcp),
        any::<String>().prop_map(|path| ProbeKind::Http { path }),
    ];
    (
        kind,
        option::of(port()),
        duration(),
        duration(),
        threshold(),
        threshold(),
    )
        .prop_map(
            |(kind, port, interval, timeout, healthy_threshold, unhealthy_threshold)| ProbeSpec {
                kind,
                port,
                interval,
                timeout,
                healthy_threshold,
                unhealthy_threshold,
            },
        )
}

fn absolute_path() -> impl Strategy<Value = String> {
    vec("[A-Za-z0-9_][A-Za-z0-9_.-]{0,8}", 1..4).prop_map(|parts| format!("/{}", parts.join("/")))
}

fn volume() -> impl Strategy<Value = Volume> {
    let source = prop_oneof![
        "[a-z0-9][a-z0-9_.-]{1,20}".prop_map(|n| VolumeSource::Named(n.parse().unwrap())),
        absolute_path().prop_map(|p| VolumeSource::Bind(p.parse().unwrap())),
    ];
    (source, absolute_path(), any::<bool>()).prop_map(|(source, target, read_only)| Volume {
        source,
        target: target.parse().unwrap(),
        read_only,
    })
}

fn service() -> impl Strategy<Value = Service> {
    let tier = prop_oneof![
        Just(Tier::Critical),
        Just(Tier::Normal),
        Just(Tier::Expendable)
    ];
    let exposure = prop_oneof![
        Just(Exposure::Internal),
        port().prop_map(|port| Exposure::Public { port }),
    ];
    let desired = prop_oneof![Just(DesiredState::Running), Just(DesiredState::Stopped)];
    let identity = (uuid(), uuid(), service_name(), image(), tier, exposure);
    let config = (
        btree_map(env_key(), any::<String>(), 0..4),
        vec(env_key(), 0..4),
        option::of(probe()),
        option::of(vec(any::<String>(), 0..3)),
        duration(),
    );
    let state = (desired, any::<bool>(), timestamp(), timestamp());
    let strategy = prop_oneof![
        Just(DeployStrategy::BlueGreen),
        Just(DeployStrategy::StopFirst)
    ];
    (identity, config, state, (vec(volume(), 0..4), strategy)).prop_map(
        |(
            (id, project_id, name, image, tier, exposure),
            (env, secrets, probe, migrate_cmd, stop_grace),
            (desired_state, shed, created_at, updated_at),
            (volumes, deploy_strategy),
        )| Service {
            id: ServiceId::from_uuid(id),
            project_id: ProjectId::from_uuid(project_id),
            name,
            image,
            tier,
            exposure,
            env: env.into_iter().collect(),
            secrets: secrets.into_iter().map(|key| SecretRef { key }).collect(),
            volumes,
            deploy_strategy,
            probe,
            command: migrate_cmd.clone(),
            migrate_cmd,
            stop_grace,
            desired_state,
            shed,
            placement: None,
            connection: None,
            created_at,
            updated_at,
        },
    )
}

fn domain() -> impl Strategy<Value = ServiceDomain> {
    let path = option::of("(/[a-z0-9._~-]{0,5}[a-z0-9]){1,3}");
    (uuid(), uuid(), hostname(), path, timestamp()).prop_map(
        |(id, service_id, hostname, path, created_at)| ServiceDomain {
            id: DomainId::from_uuid(id),
            service_id: ServiceId::from_uuid(service_id),
            hostname,
            path: path.map(|p| p.parse().unwrap()),
            created_at,
        },
    )
}

fn secret() -> impl Strategy<Value = DesiredSecret> {
    let scope = prop_oneof![
        uuid().prop_map(|id| SecretScope::Project(ProjectId::from_uuid(id))),
        uuid().prop_map(|id| SecretScope::Service(ServiceId::from_uuid(id))),
    ];
    (scope, env_key(), vec(any::<u8>(), 0..64)).prop_map(|(scope, key, value)| DesiredSecret {
        scope,
        key,
        value: SecretValue::new(value),
    })
}

fn definition() -> impl Strategy<Value = PlainDefinition> {
    (
        project(),
        service(),
        vec(domain(), 0..3),
        vec(secret(), 0..3),
    )
        .prop_map(|(project, service, mut domains, secrets)| {
            // The order of the wire: whole hosts first.
            domains.sort_by_key(|d| d.path.is_some());
            PlainDefinition {
                project,
                service,
                domains,
                secrets,
            }
        })
}

fn status() -> impl Strategy<Value = DeploymentStatus> {
    proptest::sample::select(DeploymentStatus::ALL.to_vec())
}

fn deployment() -> impl Strategy<Value = Deployment> {
    (
        (uuid(), uuid(), uuid()),
        status(),
        proptest::sample::select(DeployTrigger::ALL.to_vec()),
        timestamp(),
        option::of(timestamp()),
        option::of(any::<String>()),
    )
        .prop_map(
            |((id, service_id, release_id), status, trigger, started_at, finished_at, error)| {
                Deployment {
                    id: DeploymentId::from_uuid(id),
                    service_id: ServiceId::from_uuid(service_id),
                    release_id: ReleaseId::from_uuid(release_id),
                    node_id: None,
                    rollout_id: None,
                    status,
                    trigger,
                    started_at,
                    finished_at,
                    error,
                }
            },
        )
}

fn release() -> impl Strategy<Value = Release> {
    (
        uuid(),
        uuid(),
        image(),
        option::of(image()),
        timestamp(),
        option::of(timestamp()),
    )
        .prop_map(
            |(id, service_id, image, digest, created_at, deployed_at)| Release {
                id: ReleaseId::from_uuid(id),
                service_id: ServiceId::from_uuid(service_id),
                image,
                digest,
                created_at,
                deployed_at,
            },
        )
}

fn deployment_snapshot() -> impl Strategy<Value = DeploymentSnapshot> {
    let event = (
        uuid(),
        status(),
        any::<String>(),
        proptest::option::of(any::<String>()),
        timestamp(),
    )
        .prop_map(
            |(deployment_id, status, message, output, at)| DeploymentEvent {
                deployment_id: DeploymentId::from_uuid(deployment_id),
                status,
                message,
                output,
                at,
            },
        );
    (deployment(), vec(event, 0..5), release()).prop_map(|(deployment, events, release)| {
        DeploymentSnapshot {
            deployment,
            events,
            release,
        }
    })
}

fn service_ref() -> impl Strategy<Value = ServiceRef> {
    (uuid(), project_name(), service_name()).prop_map(|(id, project, name)| ServiceRef {
        id: ServiceId::from_uuid(id),
        project,
        name,
    })
}

fn monitor_event() -> impl Strategy<Value = MonitorEvent> {
    let state = proptest::sample::select(HealthState::ALL.to_vec());
    prop_oneof![
        (
            service_ref(),
            state.clone(),
            state,
            timestamp(),
            option::of(any::<String>())
        )
            .prop_map(
                |(service, from, to, at, reason)| MonitorEvent::HealthChanged {
                    service,
                    transition: HealthTransition {
                        from,
                        to,
                        at,
                        reason,
                    },
                }
            ),
        (service_ref(), any::<u32>(), duration(), timestamp()).prop_map(
            |(service, crashes, window, at)| MonitorEvent::CrashLoopStarted {
                service,
                crashes,
                window,
                at,
            }
        ),
        (service_ref(), timestamp())
            .prop_map(|(service, at)| MonitorEvent::CrashLoopRecovered { service, at }),
        (
            any::<String>(),
            percent(),
            percent(),
            any::<bool>(),
            timestamp()
        )
            .prop_map(|(mount, used_percent, threshold, raised, at)| {
                MonitorEvent::DiskUsage {
                    mount,
                    used_percent,
                    threshold,
                    raised,
                    at,
                }
            }),
        (
            service_ref(),
            any::<u32>(),
            option::of(any::<String>()),
            timestamp()
        )
            .prop_map(
                |(service, attempt, error, at)| MonitorEvent::AutoRestarted {
                    service,
                    attempt,
                    error,
                    at,
                }
            ),
        (any::<bool>(), vec(service_ref(), 0..4), timestamp()).prop_map(
            |(active, services, at)| MonitorEvent::Shedding {
                active,
                services,
                at,
            }
        ),
    ]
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

proptest! {
    #[test]
    fn service_definitions_round_trip(definition in definition()) {
        let decoded = through_the_wire::<_, pb::ServiceDefinition>(definition.clone());
        prop_assert_eq!(decoded, definition);
    }

    #[test]
    fn desired_snapshots_round_trip(
        services in vec((definition(), any::<i64>()), 0..3),
        complete in any::<bool>(),
    ) {
        let snapshot = DesiredSnapshot {
            services: services
                .into_iter()
                .map(|(definition, revision)| definition.into_desired(revision))
                .collect(),
            complete,
        };
        let decoded = through_the_wire::<_, pb::DesiredSnapshot>(snapshot.clone());
        prop_assert_eq!(decoded, snapshot);
    }

    #[test]
    fn deployments_round_trip(deployment in deployment()) {
        let decoded = through_the_wire::<_, pb::Deployment>(deployment.clone());
        prop_assert_eq!(decoded, deployment);
    }

    #[test]
    fn deployment_snapshots_round_trip(snapshot in deployment_snapshot()) {
        let decoded = through_the_wire::<_, pb::DeploymentSnapshot>(snapshot.clone());
        prop_assert_eq!(decoded, snapshot);
    }

    #[test]
    fn monitor_events_round_trip(event in monitor_event()) {
        let decoded = through_the_wire::<_, pb::MonitorEvent>(event.clone());
        prop_assert_eq!(decoded, event);
    }

    /// Arbitrary bytes never panic the decoder: they are either rejected by
    /// prost or decoded into a value or a `WireError`.
    #[test]
    fn arbitrary_bytes_never_panic(bytes in vec(any::<u8>(), 0..256)) {
        if let Ok(proto) = pb::ControlMessage::decode(bytes.as_slice()) {
            let _ = super::ControlMessage::from_proto(proto);
        }
        if let Ok(proto) = pb::AgentMessage::decode(bytes.as_slice()) {
            let _ = super::AgentMessage::from_proto(proto);
        }
    }
}
