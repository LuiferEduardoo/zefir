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

mod clock;
mod metrics;
mod notify;
mod probe;
mod proxy;
mod repository;
mod runtime;
mod secrets;

use std::pin::Pin;

use futures_core::Stream;

pub use clock::{Clock, ManualClock};
pub use metrics::{HostMetrics, MetricsError, MetricsSource};
pub use notify::{Alert, Notifier, NotifyError, Severity};
pub use probe::{ProbeOutcome, ProbeTarget, Prober};
pub use proxy::{
    ProxyError, ProxyGateway, ProxyRoute, ReconcileReport, RouteId, RouteTarget, Upstream,
};
pub use repository::{
    ApiTokenRepository, DeploymentRepository, DomainRepository, InstanceRepository,
    ProjectRepository, ReleaseRepository, RepositoryError, SecretRepository, ServiceRepository,
    WebhookRepository,
};
pub use runtime::{
    BindMount, ContainerEvent, ContainerEventKind, ContainerId, ContainerInfo, ContainerRuntime,
    ContainerSpec, ContainerState, ContainerStats, ImagePruneFilter, Labels, LogLine, LogOptions,
    LogStream, NetworkAttachment, NetworkSpec, PortProtocol, PruneReport, PublishedPort,
    RestartPolicy, RuntimeError,
};
pub use secrets::{CipherError, SecretCipher};

#[cfg(feature = "mocks")]
pub use {
    clock::MockClock,
    metrics::MockMetricsSource,
    notify::MockNotifier,
    probe::MockProber,
    proxy::MockProxyGateway,
    repository::{
        MockApiTokenRepository, MockDeploymentRepository, MockDomainRepository,
        MockInstanceRepository, MockProjectRepository, MockReleaseRepository, MockSecretRepository,
        MockServiceRepository, MockWebhookRepository,
    },
    runtime::MockContainerRuntime,
    secrets::MockSecretCipher,
};

/// A boxed, `Send` stream, used by ports that produce unbounded sequences (logs,
/// events).
pub type BoxStream<'a, T> = Pin<Box<dyn Stream<Item = T> + Send + 'a>>;
