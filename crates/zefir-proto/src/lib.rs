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
//! dependency on `zefir-domain`. The `Debug` output of the messages that carry
//! plaintext secrets (`Secret`, `RegistryAuth`, `S3Access`,
//! `EnrollRequest`) redacts them. The conversions
//! live in `zefir_agent::wire`. The generated client and server stubs are transport-agnostic (no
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

// `Debug` of the messages that carry plaintext secrets: the secret is replaced
// by its length, so logging a message (or a struct holding one) never leaks it.

impl std::fmt::Debug for v1::Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Secret")
            .field("scope", &self.scope)
            .field("key", &self.key)
            .field("value_len", &self.value.len())
            .finish()
    }
}

impl std::fmt::Debug for v1::secret::Scope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::ProjectId(id) => f.debug_tuple("ProjectId").field(id).finish(),
            Self::ServiceId(id) => f.debug_tuple("ServiceId").field(id).finish(),
        }
    }
}

impl std::fmt::Debug for v1::RegistryAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegistryAuth")
            .field("host", &self.host)
            .field("username", &self.username)
            .field("password_len", &self.password.len())
            .finish()
    }
}

impl std::fmt::Debug for v1::S3Access {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("S3Access")
            .field("destination_id", &self.destination_id)
            .field("endpoint", &self.endpoint)
            .field("bucket", &self.bucket)
            .field("access_key_id", &self.access_key_id)
            .field("secret_key_len", &self.secret_key.len())
            .finish_non_exhaustive()
    }
}

impl std::fmt::Debug for v1::EnrollRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EnrollRequest")
            .field("token", &"<redacted>")
            .field("name", &self.name)
            .field("tags", &self.tags)
            .field("csr_pem", &self.csr_pem)
            .field("agent_version", &self.agent_version)
            .finish()
    }
}

#[cfg(test)]
mod tests {
    use prost::Message as _;

    use super::v1::{
        AgentMessage, ControlMessage, Deploy, Deployment, DeploymentStatus, Empty, Exposure, Hello,
        Project, Reply, Secret, Service, ServiceDefinition, ServicePathDomain, agent_message,
        command, control_message, exposure, reply, secret,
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
            path_domains: vec![ServicePathDomain {
                hostname: "shop.example".to_owned(),
                path: "/api".to_owned(),
                ..ServicePathDomain::default()
            }],
            secrets: vec![Secret {
                key: "TOKEN".to_owned(),
                scope: Some(secret::Scope::ServiceId(
                    "0190f0a0-0000-7000-8000-000000000002".to_owned(),
                )),
                value: b"s3cr3t".to_vec(),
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
                    registry_auth: Some(super::v1::RegistryAuth {
                        host: "ghcr.io".to_owned(),
                        username: "acme-bot".to_owned(),
                        password: b"ghp_token".to_vec(),
                    }),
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
                capabilities: vec!["self-update".to_owned()],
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
    fn debug_never_prints_secret_material() {
        let printed = format!("{:?}", definition());
        assert!(!printed.contains("s3cr3t"), "{printed}");
        assert!(!printed.contains("115, 51"), "{printed}");
        assert!(printed.contains("value_len: 6"), "{printed}");

        let enroll = super::v1::EnrollRequest {
            token: "enroll-token-canary".to_owned(),
            ..super::v1::EnrollRequest::default()
        };
        assert!(!format!("{enroll:?}").contains("canary"));

        let auth = super::v1::RegistryAuth {
            host: "ghcr.io".to_owned(),
            username: "acme-bot".to_owned(),
            password: b"registry-canary".to_vec(),
        };
        let printed = format!("{auth:?}");
        assert!(!printed.contains("canary"), "{printed}");
        assert!(!printed.contains("114, 101"), "{printed}");
        assert!(printed.contains("password_len: 15"), "{printed}");
    }

    #[test]
    fn a_deploy_without_registry_auth_decodes_as_before() {
        // An older Control Plane never sets field 4: the agent sees `None`.
        let old = Deploy {
            deployment: None,
            release: None,
            definition: Some(definition()),
            registry_auth: None,
        };
        let decoded = Deploy::decode(old.encode_to_vec().as_slice()).unwrap();
        assert_eq!(decoded.registry_auth, None);
        assert_eq!(decoded, old);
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
