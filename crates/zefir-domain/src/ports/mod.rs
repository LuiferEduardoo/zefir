//! Ports: the interfaces through which the domain and the use cases reach the outside
//! world. Adapters in `zefir-adapters` implement them.
//!
//! # Async traits
//!
//! Async ports use the [`async_trait`] macro rather than native `async fn` in traits.
//! Use cases hold ports as `Arc<dyn Port>` (so the composition root can pick
//! implementations at runtime and tests can inject mocks), and native async trait
//! methods are not yet object-safe. `async_trait` boxes the returned futures, which is
//! negligible next to the Docker, HTTP and SQL calls behind these ports. All futures
//! are `Send`.
//!
//! With the `mocks` feature enabled, `mockall` generates a `Mock*` type for every port
//! (for example `MockContainerRuntime`).

mod agent_state;
mod backup;
mod clock;
mod discovery;
mod exec;
mod github;
mod metrics;
mod migration;
mod notify;
mod pki;
mod probe;
mod proxy;
mod repository;
mod runtime;
mod secrets;
mod update;

use std::pin::Pin;

use futures_core::Stream;

pub use agent_state::{AppliedCommandRepository, DesiredStateRepository, OutboxRepository};
pub use backup::{
    ActiveBackup, BackupDestinationRepository, BackupJobRecord, BackupJobRepository,
    BackupPolicyRepository, BackupQuery, BackupRepository, BackupStore, BackupStores, BackupUpload,
    ByteStream, StaleUpload, StoreError, VerifiedBackup,
};
pub use clock::{Clock, ManualClock};
pub use discovery::{
    ContainerDiscovery, DiscoveryError, HostInspector, HostListener, NginxConfigSource,
};
pub use exec::{ContainerExec, EXEC_STDERR_TAIL_BYTES, ExecEvent, ExecOutput, ExecSpec};
pub use github::{
    AppAuth, AppCredentials, BuildError, BuildLogSink, BuildSecrets, BuildSpec, GithubApi,
    GithubError, ImageBuilder, InstallationInfo, RepositoryInfo,
};
pub use metrics::{
    DiskUsage, HostDetails, HostMetrics, InterfaceRate, MetricsError, MetricsSource,
};
pub use migration::{
    MigrationError, MigrationEvent, MigrationExecutor, MigrationOutcome, MigrationProgress,
};
pub use notify::{HeartbeatPinger, Notifier, NotifyError};
pub use pki::{CertificateIssuer, IssueError, IssuedCertificate};
pub use probe::{ProbeOutcome, ProbeTarget, Prober};
pub use proxy::{
    ObservedRoute, ProxyError, ProxyGateway, ProxyRoute, ReconcileReport, RouteId, RouteTarget,
    Upstream,
};
pub use repository::{
    AlertChannelRepository, AlertQuery, AlertRepository, ApiTokenRepository, AuditRepository,
    BuildRepository, DeploymentRepository, DomainRepository, EnrollTokenRepository,
    GitSourceRepository, GithubRepository, InstanceRepository, MetricRollupRepository,
    NodeRepository, ProjectRepository, RegistryCredentialRepository, ReleaseRepository,
    RepositoryError, SecretRepository, ServiceRepository, SessionRepository, ShedStateRepository,
    UserRepository, WebhookRepository,
};
pub use runtime::{
    BindMount, ContainerEvent, ContainerEventKind, ContainerId, ContainerInfo, ContainerRuntime,
    ContainerSpec, ContainerState, ContainerStats, ImagePruneFilter, Labels, LogLine, LogOptions,
    LogStream, NetworkAttachment, NetworkSpec, PortProtocol, PruneReport, PublishedPort,
    RestartPolicy, RuntimeError,
};
pub use secrets::{CipherError, PasswordHasher, SecretCipher};
pub use update::{FeedError, ReleaseFeed, UpdateRepository};

#[cfg(feature = "mocks")]
pub use {
    agent_state::{MockAppliedCommandRepository, MockDesiredStateRepository, MockOutboxRepository},
    backup::{
        MockBackupDestinationRepository, MockBackupJobRepository, MockBackupPolicyRepository,
        MockBackupRepository, MockBackupStore, MockBackupStores,
    },
    clock::MockClock,
    discovery::{MockContainerDiscovery, MockHostInspector, MockNginxConfigSource},
    exec::MockContainerExec,
    metrics::MockMetricsSource,
    notify::{MockHeartbeatPinger, MockNotifier},
    pki::MockCertificateIssuer,
    probe::MockProber,
    proxy::MockProxyGateway,
    repository::{
        MockAlertChannelRepository, MockAlertRepository, MockApiTokenRepository,
        MockAuditRepository, MockBuildRepository, MockDeploymentRepository, MockDomainRepository,
        MockEnrollTokenRepository, MockGitSourceRepository, MockGithubRepository,
        MockInstanceRepository, MockMetricRollupRepository, MockNodeRepository,
        MockProjectRepository, MockRegistryCredentialRepository, MockReleaseRepository,
        MockSecretRepository, MockServiceRepository, MockSessionRepository,
        MockShedStateRepository, MockUserRepository, MockWebhookRepository,
    },
    runtime::MockContainerRuntime,
    secrets::{MockPasswordHasher, MockSecretCipher},
};

/// A boxed, `Send` stream, used by ports that produce unbounded sequences (logs,
/// events).
pub type BoxStream<'a, T> = Pin<Box<dyn Stream<Item = T> + Send + 'a>>;
