//! # zefir-domain
//!
//! The pure core of Zefir: entities, value objects, validation rules, policies and
//! the **ports** (traits) that the outside world must implement.
//!
//! This crate performs no I/O, owns no async runtime and knows nothing about Docker,
//! HTTP or SQL. Adapters (`zefir-adapters`) and applications (`zefir-agent`,
//! `zefir-control`, `zefir-cli`) depend on it; it never depends on them.
//!
//! Values are validated when they are constructed ("parse, don't validate"): a
//! [`ServiceName`], [`Hostname`] or [`ImageRef`] that exists is valid. Aggregates such
//! as [`Service`] additionally expose `validate` methods for cross-field rules.

mod alert;
mod auth;
mod build;
mod certificate;
mod command;
mod connection;
mod deploy;
mod desired;
mod enroll;
mod error;
mod github;
mod hostname;
mod id;
mod image;
mod instance;
mod name;
pub mod naming;
mod node;
mod outbox;
pub mod output;
mod placement;
mod probe;
mod project;
mod registry;
mod release;
mod rollout;
mod route_match;
mod secret;
mod service;
mod source;
mod time;
mod volume;

pub mod backup;
pub mod compose;
pub mod migration;
pub mod monitor;
pub mod ports;
pub mod routing;
pub mod shedding;
pub mod update;

pub use alert::{
    Alert, AlertChannel, AlertKind, AlertManager, AlertPolicy, AlertRecord, AlertStatus,
    ChannelConfig, ChannelKind, Severity, Suppression,
};
pub use auth::{
    Actor, ActorKind, ApiToken, AuditEntry, LoginThrottle, MAX_PASSWORD_LEN, MIN_PASSWORD_LEN,
    Scope, Session, User, Username, scopes_allow, validate_password,
};
pub use build::{Build, BuildStatus, BuildTrigger, InvalidBuildTransition, LogTail};
pub use certificate::{CertificatePolicy, Validity};
pub use command::AppliedCommand;
pub use connection::{PASSWORD_PLACEHOLDER, ServiceConnection};
pub use deploy::{DeployMachine, InvalidTransition};
pub use desired::{CachedService, DesiredSecret, DesiredService, DesiredSnapshot, DesiredSpec};
pub use enroll::{EnrollClaim, EnrollError, EnrollGrant, EnrollPolicy, EnrollToken};
pub use error::ValidationError;
pub use github::{
    AppSecretKind, DELIVERY_TTL, GithubApp, GithubInstallation, GithubState, MAX_APP_NAME_LEN,
    STATE_TTL, StatePurpose, github_app_name, validate_github_login,
};
pub use hostname::Hostname;
pub use id::{
    AlertChannelId, AlertId, ApiTokenId, BackupDestinationId, BackupId, BackupPolicyId, BuildId,
    CommandId, DeploymentId, DomainId, EnrollTokenId, GithubAppId, NodeId, ProjectId,
    RegistryCredentialId, ReleaseId, RolloutId, SecretId, ServiceId, SessionId, UserId,
};
pub use image::ImageRef;
pub use instance::ServiceInstance;
pub use name::{MAX_SLUG_LEN, NodeName, NodeTag, ProjectName, ServiceName};
pub use node::{Node, NodeCertificate, NodeRecord, NodeStatus};
pub use outbox::{
    DeploymentSnapshot, OutboxBound, OutboxEntry, OutboxKind, OutboxPayload, OutboxSeq,
};
pub use placement::{NodeView, Placement, PlacementError, PlacementTargets, resolve};
pub use probe::{ProbeKind, ProbeSpec};
pub use project::{DisplayName, MAX_DISPLAY_NAME_LEN, Project};
pub use registry::{
    DOCKER_HUB, MAX_REGISTRY_PASSWORD_LEN, MAX_REGISTRY_USERNAME_LEN, RegistryAuth,
    RegistryCredential, RegistryHost, validate_registry_password, validate_registry_username,
};
pub use release::{DeployTrigger, Deployment, DeploymentEvent, DeploymentStatus, Release};
pub use rollout::RolloutStatus;
pub use route_match::{PATH_ROUTING_CAPABILITY, RouteMatch, RoutePath};
pub use secret::{EnvKey, SealedSecret, Secret, SecretRef, SecretScope, SecretValue};
pub use service::{DeployStrategy, DesiredState, EnvVars, Exposure, Service, ServiceDomain, Tier};
pub use source::{
    BUILD_IMAGE_NAMESPACE, BranchName, CommitInfo, CommitSha, GitSource, MAX_BUILD_ARG_LEN,
    MAX_BUILD_ARGS, MAX_COMMIT_MESSAGE_CHARS, RepoPath, RepositoryName, SHORT_SHA_LEN,
    build_repository, build_tag,
};
pub use time::Timestamp;
pub use volume::{BindPolicy, ContainerPath, HostPath, Volume, VolumeName, VolumeSource};
