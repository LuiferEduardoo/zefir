//! # zefir-proto
//!
//! The Agent <-> Control Plane protocol (`zefir.agent.v1`), generated from
//! `proto/zefir/agent/v1/agent.proto` by `tonic-prost-build` with a vendored
//! `protoc`.
//!
//! A node's agent opens one long-lived, bidirectional `AgentService.Connect`
//! stream over mTLS: it sends [`v1::AgentMessage`]s (hello, heartbeats, metrics,
//! durable outbox entries, replies, log chunks) and receives
//! [`v1::ControlMessage`]s (welcome, acks, desired state, idempotent commands,
//! queries, log requests). `Enroll` and `RenewCertificate` issue node
//! certificates.
//!
//! This crate holds the wire types only: no mapping, no validation and no
//! dependency on `zefir-domain`. The conversions live in `zefir_agent::wire`.
//! The generated client and server stubs are transport-agnostic (no
//! `tonic::transport`), so callers choose the channel or listener.

/// Version 1 of the protocol (package `zefir.agent.v1`).
#[allow(
    missing_docs,
    clippy::pedantic,
    clippy::all,
    clippy::unwrap_used,
    clippy::expect_used
)]
pub mod v1 {
    tonic::include_proto!("zefir.agent.v1");
}

#[cfg(test)]
mod tests {
    use prost::Message as _;

    use super::v1::{
        AgentMessage, ControlMessage, Deploy, Deployment, DeploymentStatus, Empty, Exposure, Hello,
        Project, Reply, Secret, Service, ServiceDefinition, agent_message, command,
        control_message, exposure, reply, secret,
    };

    fn definition() -> ServiceDefinition {
        ServiceDefinition {
            project: Some(Project {
                id: "0190f0a0-0000-7000-8000-000000000001".to_owned(),
                name: "shop".to_owned(),
                internal_network: false,
                created_at: 1,
            }),
            service: Some(Service {
                id: "0190f0a0-0000-7000-8000-000000000002".to_owned(),
                name: "api".to_owned(),
                exposure: Some(Exposure {
                    kind: Some(exposure::Kind::PublicPort(8080)),
                }),
                env: [("A".to_owned(), "1".to_owned())].into(),
                secret_keys: vec!["TOKEN".to_owned()],
                ..Service::default()
            }),
            domains: Vec::new(),
            secrets: vec![Secret {
                key: "TOKEN".to_owned(),
                scope: Some(secret::Scope::ServiceId(
                    "0190f0a0-0000-7000-8000-000000000002".to_owned(),
                )),
                value: b"s3cr3t".to_vec(),
                ..Secret::default()
            }],
        }
    }

    #[test]
    fn control_message_round_trips() {
        let message = ControlMessage {
            message: Some(control_message::Message::Command(super::v1::Command {
                command_id: "0190f0a0-0000-7000-8000-0000000000ff".to_owned(),
                deadline: 42,
                kind: Some(command::Kind::Deploy(Deploy {
                    deployment: Some(Deployment {
                        status: DeploymentStatus::Queued.into(),
                        ..Deployment::default()
                    }),
                    release: None,
                    definition: Some(definition()),
                })),
            })),
        };
        let bytes = message.encode_to_vec();
        assert_eq!(ControlMessage::decode(bytes.as_slice()).unwrap(), message);
    }

    #[test]
    fn agent_message_round_trips() {
        for message in [
            agent_message::Message::Hello(Hello {
                agent_version: "0.1.0".to_owned(),
                desired_revisions: Vec::new(),
                outbox_head: 7,
            }),
            agent_message::Message::Reply(Reply {
                request_id: "r".to_owned(),
                result: Some(reply::Result::Ok(Empty {})),
            }),
        ] {
            let message = AgentMessage {
                message: Some(message),
            };
            let bytes = message.encode_to_vec();
            assert_eq!(AgentMessage::decode(bytes.as_slice()).unwrap(), message);
        }
    }

    #[test]
    fn unknown_enum_values_decode_as_unspecified() {
        let deployment = Deployment {
            status: 99,
            ..Deployment::default()
        };
        let decoded = Deployment::decode(deployment.encode_to_vec().as_slice()).unwrap();
        assert!(DeploymentStatus::try_from(decoded.status).is_err());
        assert_eq!(
            DeploymentStatus::try_from(0).unwrap(),
            DeploymentStatus::Unspecified
        );
    }
}
