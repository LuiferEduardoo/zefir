//! Persistence ports for the Control Plane's intent (projects, services, domains,
//! secrets) and history.

use std::collections::BTreeSet;

use async_trait::async_trait;
use thiserror::Error;

use crate::monitor::{MetricSubject, Rollup};
use crate::shedding::{ShedPolicy, ShedSnapshot};
use crate::{
    AlertChannel, AlertChannelId, AlertRecord, ApiToken, ApiTokenId, AuditEntry, Build, BuildId,
    Deployment, DeploymentEvent, DeploymentId, DomainId, EnrollToken, EnrollTokenId, EnvKey,
    GitSource, GithubApp, GithubAppId, GithubInstallation, GithubState, Hostname, ImageRef, Node,
    NodeCertificate, NodeId, NodeName, NodeRecord, NodeStatus, NodeTag, Project, ProjectId,
    ProjectName, RegistryCredential, RegistryHost, Release, ReleaseId, RolloutId, Scope,
    SealedSecret, Secret, SecretScope, Service, ServiceDomain, ServiceId, ServiceInstance,
    ServiceName, Session, SessionId, Timestamp, User, UserId, Username,
};

/// A persistence failure.
#[derive(Debug, Error)]
pub enum RepositoryError {
    /// The referenced record does not exist.
    #[error("{entity} `{id}` not found")]
    NotFound {
        /// Entity type (for example `"service"`).
        entity: &'static str,
        /// Identifier or name that was looked up.
        id: String,
    },
    /// A uniqueness or reference constraint was violated (duplicate name, unknown
    /// parent, ...).
    #[error("conflict: {0}")]
    Conflict(String),
    /// Stored data could not be mapped back to valid domain values.
    #[error("corrupt record: {0}")]
    Corrupt(String),
    /// The storage backend failed.
    #[error("storage backend error: {0}")]
    Backend(#[source] Box<dyn std::error::Error + Send + Sync>),
}

/// Stores [`Project`]s.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ProjectRepository: Send + Sync {
    /// Inserts a new project.
    async fn insert(&self, project: &Project) -> Result<(), RepositoryError>;
    /// Updates an existing project.
    async fn update(&self, project: &Project) -> Result<(), RepositoryError>;
    /// Loads a project by id.
    async fn get(&self, id: ProjectId) -> Result<Option<Project>, RepositoryError>;
    /// Loads a project by name.
    async fn find_by_name(&self, name: &ProjectName) -> Result<Option<Project>, RepositoryError>;
    /// Lists every project, ordered by name.
    async fn list(&self) -> Result<Vec<Project>, RepositoryError>;
    /// Deletes a project and, in cascade, its services and their domains.
    async fn delete(&self, id: ProjectId) -> Result<(), RepositoryError>;
}

/// Stores [`Service`]s.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ServiceRepository: Send + Sync {
    /// Inserts a new service.
    async fn insert(&self, service: &Service) -> Result<(), RepositoryError>;
    /// Updates an existing service.
    async fn update(&self, service: &Service) -> Result<(), RepositoryError>;
    /// Loads a service by id.
    async fn get(&self, id: ServiceId) -> Result<Option<Service>, RepositoryError>;
    /// Loads a service by project and name.
    async fn find_by_name(
        &self,
        project: ProjectId,
        name: &ServiceName,
    ) -> Result<Option<Service>, RepositoryError>;
    /// Lists the services of a project, ordered by name.
    async fn list_by_project(&self, project: ProjectId) -> Result<Vec<Service>, RepositoryError>;
    /// Deletes a service and, in cascade, its domains.
    async fn delete(&self, id: ServiceId) -> Result<(), RepositoryError>;
}

/// Stores [`ServiceDomain`]s. A hostname with its path (or without one) is unique
/// across the Control Plane.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait DomainRepository: Send + Sync {
    /// Attaches a domain to a service.
    async fn insert(&self, domain: &ServiceDomain) -> Result<(), RepositoryError>;
    /// Lists the domains of a service, ordered by hostname and path.
    async fn list_by_service(
        &self,
        service: ServiceId,
    ) -> Result<Vec<ServiceDomain>, RepositoryError>;
    /// Lists the domains on a hostname, with any path or none, ordered by path.
    async fn list_by_hostname(
        &self,
        hostname: &Hostname,
    ) -> Result<Vec<ServiceDomain>, RepositoryError>;
    /// Detaches a domain.
    async fn delete(&self, id: DomainId) -> Result<(), RepositoryError>;
}

/// Stores encrypted [`Secret`]s. Keys are unique per scope.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait SecretRepository: Send + Sync {
    /// Inserts a secret, or replaces the sealed value of the secret with the same
    /// scope and key (keeping its id and creation time).
    async fn upsert(&self, secret: &Secret) -> Result<(), RepositoryError>;
    /// Loads one secret.
    async fn get(
        &self,
        scope: SecretScope,
        key: &EnvKey,
    ) -> Result<Option<Secret>, RepositoryError>;
    /// Lists the secrets of a scope, ordered by key.
    async fn list(&self, scope: SecretScope) -> Result<Vec<Secret>, RepositoryError>;
    /// Deletes a secret; returns `false` if it did not exist.
    async fn delete(&self, scope: SecretScope, key: &EnvKey) -> Result<bool, RepositoryError>;
}

/// Stores [`RegistryCredential`]s (sealed). Hosts are unique.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait RegistryCredentialRepository: Send + Sync {
    /// Inserts a credential, or replaces the username and sealed password of
    /// the credential with the same host (keeping its id and creation time).
    async fn upsert(&self, credential: &RegistryCredential) -> Result<(), RepositoryError>;
    /// Loads the credential of a host.
    async fn get(&self, host: &RegistryHost)
    -> Result<Option<RegistryCredential>, RepositoryError>;
    /// Lists every credential, ordered by host.
    async fn list(&self) -> Result<Vec<RegistryCredential>, RepositoryError>;
    /// Deletes the credential of a host; returns `false` if there was none.
    async fn delete(&self, host: &RegistryHost) -> Result<bool, RepositoryError>;
}

/// Stores [`Release`]s.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ReleaseRepository: Send + Sync {
    /// Records a new release.
    async fn insert(&self, release: &Release) -> Result<(), RepositoryError>;
    /// Loads a release.
    async fn get(&self, id: ReleaseId) -> Result<Option<Release>, RepositoryError>;
    /// Records that a release went live, with the digest its image resolved to.
    async fn mark_deployed(
        &self,
        id: ReleaseId,
        digest: Option<ImageRef>,
        at: Timestamp,
    ) -> Result<(), RepositoryError>;
    /// The last `limit` deployed releases of a service, most recent first.
    async fn list_deployed(
        &self,
        service: ServiceId,
        limit: usize,
    ) -> Result<Vec<Release>, RepositoryError>;
    /// Every image reference (requested and digest) of every release of a service.
    async fn images_of_service(&self, service: ServiceId)
    -> Result<Vec<ImageRef>, RepositoryError>;
    /// The image references (requested and digest) of the last `keep` deployed
    /// releases of *every* service: images that must never be pruned.
    async fn retained_images(&self, keep: usize) -> Result<Vec<ImageRef>, RepositoryError>;
}

/// Stores [`Deployment`]s and their progress events.
///
/// Implementations enforce the deploy lock: inserting a deployment while another
/// one of the same service is active on the same node
/// ([`Deployment::node_id`]) fails with [`RepositoryError::Conflict`].
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait DeploymentRepository: Send + Sync {
    /// Records a new deployment (taking the service's deploy lock).
    async fn insert(&self, deployment: &Deployment) -> Result<(), RepositoryError>;
    /// Records the deployments of a rollout: all of them, or none when one
    /// fails (for example [`RepositoryError::Conflict`] when one of its nodes
    /// is locked).
    async fn insert_all(&self, deployments: &[Deployment]) -> Result<(), RepositoryError>;
    /// Persists a deployment's status, finish time and error (its node never
    /// changes).
    async fn update(&self, deployment: &Deployment) -> Result<(), RepositoryError>;
    /// Loads a deployment.
    async fn get(&self, id: DeploymentId) -> Result<Option<Deployment>, RepositoryError>;
    /// The last `limit` deployments of a service, most recent first.
    async fn list_by_service(
        &self,
        service: ServiceId,
        limit: usize,
    ) -> Result<Vec<Deployment>, RepositoryError>;
    /// The last `limit` deployments of every service, most recent first.
    async fn list_recent(&self, limit: usize) -> Result<Vec<Deployment>, RepositoryError>;
    /// The deployments of a rollout ([`Deployment::rollout_id`]), oldest
    /// first.
    async fn list_by_rollout(&self, rollout: RolloutId)
    -> Result<Vec<Deployment>, RepositoryError>;
    /// Every deployment that is not finished, oldest first.
    async fn list_active(&self) -> Result<Vec<Deployment>, RepositoryError>;
    /// Appends a progress event and returns `true`, or returns `false` when the
    /// store keeps events unique and already holds the same one (deployment,
    /// status, message and time). The Control Plane's store does, so an event
    /// reported by two writers at once is still recorded once.
    async fn append_event(&self, event: &DeploymentEvent) -> Result<bool, RepositoryError>;
    /// The events of a deployment, in order.
    async fn events(&self, id: DeploymentId) -> Result<Vec<DeploymentEvent>, RepositoryError>;
}

/// Stores the live [`ServiceInstance`] of each service on this node (agent side).
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait InstanceRepository: Send + Sync {
    /// The live instance of a service, if it was ever deployed on this node.
    async fn get(&self, service: ServiceId) -> Result<Option<ServiceInstance>, RepositoryError>;
    /// Records the live instance of a service, replacing the previous one.
    async fn put(&self, instance: &ServiceInstance) -> Result<(), RepositoryError>;
    /// Forgets a service (after it was removed from this node).
    async fn delete(&self, service: ServiceId) -> Result<(), RepositoryError>;
    /// Every live instance.
    async fn list(&self) -> Result<Vec<ServiceInstance>, RepositoryError>;
}

/// Stores hashed [`ApiToken`]s.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ApiTokenRepository: Send + Sync {
    /// Records a new token.
    async fn insert(&self, token: &ApiToken) -> Result<(), RepositoryError>;
    /// Finds the token with this hash.
    async fn find_by_hash(&self, hash: &[u8]) -> Result<Option<ApiToken>, RepositoryError>;
    /// Records a successful authentication.
    async fn touch(&self, id: ApiTokenId, at: Timestamp) -> Result<(), RepositoryError>;
    /// Lists every token, ordered by name.
    async fn list(&self) -> Result<Vec<ApiToken>, RepositoryError>;
    /// Revokes a token; returns `false` if it did not exist.
    async fn delete(&self, id: ApiTokenId) -> Result<bool, RepositoryError>;
    /// Revokes every token created by a user; returns how many.
    async fn delete_by_user(&self, user: UserId) -> Result<u64, RepositoryError>;
}

/// Stores dashboard [`User`]s.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait UserRepository: Send + Sync {
    /// Records a new user; [`RepositoryError::Conflict`] if the name is taken.
    async fn insert(&self, user: &User) -> Result<(), RepositoryError>;
    /// Replaces a user's password hash.
    async fn set_password(
        &self,
        id: UserId,
        password_hash: &str,
        at: Timestamp,
    ) -> Result<(), RepositoryError>;
    /// Changes a user's role.
    async fn set_role(&self, id: UserId, role: Scope, at: Timestamp)
    -> Result<(), RepositoryError>;
    /// Loads a user.
    async fn get(&self, id: UserId) -> Result<Option<User>, RepositoryError>;
    /// Finds a user by login name.
    async fn find_by_username(&self, username: &Username) -> Result<Option<User>, RepositoryError>;
    /// Every user, by name.
    async fn list(&self) -> Result<Vec<User>, RepositoryError>;
    /// Number of users.
    async fn count(&self) -> Result<u64, RepositoryError>;
    /// Deletes a user; returns `false` if it did not exist.
    async fn delete(&self, id: UserId) -> Result<bool, RepositoryError>;
}

/// Stores browser [`Session`]s (server-side session store).
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait SessionRepository: Send + Sync {
    /// Records a new session.
    async fn insert(&self, session: &Session) -> Result<(), RepositoryError>;
    /// Finds a session by the hash of its cookie value.
    async fn find_by_hash(&self, hash: &[u8]) -> Result<Option<Session>, RepositoryError>;
    /// Records activity on a session.
    async fn touch(&self, id: SessionId, at: Timestamp) -> Result<(), RepositoryError>;
    /// The sessions of a user, most recent first.
    async fn list_by_user(&self, user: UserId) -> Result<Vec<Session>, RepositoryError>;
    /// Revokes one session; returns `false` if it did not exist.
    async fn delete(&self, id: SessionId) -> Result<bool, RepositoryError>;
    /// Revokes every session of a user except `keep`; returns how many.
    async fn delete_by_user(
        &self,
        user: UserId,
        keep: Option<SessionId>,
    ) -> Result<u64, RepositoryError>;
    /// Deletes sessions whose absolute expiry is before `now`, or idle since before
    /// `idle_before`; returns how many.
    async fn purge(&self, now: Timestamp, idle_before: Timestamp) -> Result<u64, RepositoryError>;
}

/// Stores the append-only audit log.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait AuditRepository: Send + Sync {
    /// Appends an entry (its `id` is ignored) and returns the assigned id.
    async fn record(&self, entry: &AuditEntry) -> Result<i64, RepositoryError>;
    /// The last `limit` entries with an id below `before` (all when `None`),
    /// newest first.
    async fn list(
        &self,
        limit: usize,
        before: Option<i64>,
    ) -> Result<Vec<AuditEntry>, RepositoryError>;
}

/// Stores per-service webhook signing secrets (sealed) and the replay-protection
/// nonces of accepted webhooks.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait WebhookRepository: Send + Sync {
    /// Sets (or replaces) the sealed signing secret of a service.
    async fn set_secret(
        &self,
        service: ServiceId,
        sealed: &SealedSecret,
        at: Timestamp,
    ) -> Result<(), RepositoryError>;
    /// The sealed signing secret of a service, if one was generated.
    async fn secret(&self, service: ServiceId) -> Result<Option<SealedSecret>, RepositoryError>;
    /// Records a nonce; returns `false` if it was already recorded (a replay).
    async fn record_nonce(
        &self,
        nonce: &str,
        service: ServiceId,
        at: Timestamp,
    ) -> Result<bool, RepositoryError>;
    /// Forgets nonces received before `before`; returns how many were removed.
    async fn purge_nonces(&self, before: Timestamp) -> Result<u64, RepositoryError>;
}

/// Which alerts to list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlertQuery {
    /// At most this many records.
    pub limit: usize,
    /// Only alerts raised strictly before this time (pagination).
    pub before: Option<Timestamp>,
    /// Only conditions that are still firing.
    pub open_only: bool,
}

/// Stores the alert history.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait AlertRepository: Send + Sync {
    /// Records an alert.
    async fn insert(&self, record: &AlertRecord) -> Result<(), RepositoryError>;
    /// Marks the open record with this fingerprint resolved (and, if the
    /// resolution was notified, notified at `notified_at`). Returns `false` if no
    /// record was open.
    async fn resolve(
        &self,
        fingerprint: &str,
        at: Timestamp,
        notified_at: Option<Timestamp>,
    ) -> Result<bool, RepositoryError>;
    /// Resolves every open record (at startup: conditions are re-detected from
    /// scratch). Returns how many were open.
    async fn resolve_all_open(&self, at: Timestamp) -> Result<u64, RepositoryError>;
    /// Lists records, most recent first.
    async fn list(&self, query: AlertQuery) -> Result<Vec<AlertRecord>, RepositoryError>;
}

/// Stores notification channels (with sealed configurations).
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait AlertChannelRepository: Send + Sync {
    /// Inserts a channel; fails with [`RepositoryError::Conflict`] on a duplicate
    /// name.
    async fn insert(&self, channel: &AlertChannel) -> Result<(), RepositoryError>;
    /// Replaces a channel.
    async fn update(&self, channel: &AlertChannel) -> Result<(), RepositoryError>;
    /// Loads a channel.
    async fn get(&self, id: AlertChannelId) -> Result<Option<AlertChannel>, RepositoryError>;
    /// Lists every channel, ordered by name.
    async fn list(&self) -> Result<Vec<AlertChannel>, RepositoryError>;
    /// Deletes a channel; returns `false` if it did not exist.
    async fn delete(&self, id: AlertChannelId) -> Result<bool, RepositoryError>;
}

/// Stores 1-minute metric rollups (agent side).
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait MetricRollupRepository: Send + Sync {
    /// Inserts rollups, replacing any with the same subject, metric and bucket.
    async fn upsert(&self, rollups: &[Rollup]) -> Result<(), RepositoryError>;
    /// Rollups of a subject with `from <= bucket_start <= to`.
    async fn range(
        &self,
        subject: MetricSubject,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<Rollup>, RepositoryError>;
    /// Deletes rollups of buckets starting before `before`; returns how many.
    async fn delete_before(&self, before: Timestamp) -> Result<u64, RepositoryError>;
}

/// Stores the one-time [`EnrollToken`]s of node enrollment (Control Plane side,
/// `enroll_tokens`). Only token hashes are stored.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait EnrollTokenRepository: Send + Sync {
    /// Records a new token.
    async fn insert(&self, token: &EnrollToken) -> Result<(), RepositoryError>;
    /// Finds the token with this hash, used or not, expired or not: the caller
    /// checks it with [`crate::EnrollPolicy::redeem`].
    async fn find_by_hash(&self, hash: &[u8]) -> Result<Option<EnrollToken>, RepositoryError>;
    /// Every token, newest first.
    async fn list(&self) -> Result<Vec<EnrollToken>, RepositoryError>;
    /// Redeems token `id` at `at` and records the node it enrolls, with its
    /// tags and certificate, in one transaction: the token is marked used (by
    /// `node`) only if it is unused and unexpired at `at`, and the node is
    /// inserted only if the token could be marked.
    ///
    /// [`RepositoryError::Conflict`] if the token is used, expired or unknown
    /// (a concurrent redemption won), or if the node's name or certificate is
    /// taken; nothing is written then.
    async fn redeem(
        &self,
        id: EnrollTokenId,
        node: &Node,
        certificate: &NodeCertificate,
        at: Timestamp,
    ) -> Result<(), RepositoryError>;
    /// Deletes an unused token (an administrator withdraws it); returns
    /// `false` if no unused token has this id.
    async fn delete_unused(&self, id: EnrollTokenId) -> Result<bool, RepositoryError>;
    /// Deletes the unused tokens that expired before `before`; returns how
    /// many. Redeemed tokens are kept: they record who enrolled each node.
    async fn delete_expired(&self, before: Timestamp) -> Result<u64, RepositoryError>;
}

/// Stores the [`Node`]s of the fleet and their liveness (Control Plane side,
/// `nodes` and `node_tags`).
///
/// Liveness updates are atomic and follow the domain transitions:
/// [`Self::record_seen`] applies [`NodeStatus::connected`] and
/// [`Self::record_disconnected`] applies [`NodeStatus::disconnected`], so a
/// node revoked meanwhile stays revoked.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait NodeRepository: Send + Sync {
    /// Records a new node, [`NodeStatus::Pending`] and never seen, with its tags.
    async fn insert(&self, node: &Node) -> Result<(), RepositoryError>;
    /// Records a new remote node like [`Self::insert`], authenticated by
    /// `certificate`.
    ///
    /// [`RepositoryError::Conflict`] if the name or the certificate is taken.
    async fn insert_with_certificate(
        &self,
        node: &Node,
        certificate: &NodeCertificate,
    ) -> Result<(), RepositoryError>;
    /// Loads a node.
    async fn get(&self, id: NodeId) -> Result<Option<NodeRecord>, RepositoryError>;
    /// Every node, by name.
    async fn list(&self) -> Result<Vec<NodeRecord>, RepositoryError>;
    /// The node whose current or previous certificate has `fingerprint`
    /// (lowercase hex SHA-256 of the DER certificate), whatever its status or
    /// the certificate's expiry: the caller checks them with
    /// [`NodeRecord::authenticates`].
    ///
    /// [`RepositoryError::Corrupt`] if two nodes claim the fingerprint (one
    /// as its current certificate, the other as its previous one).
    async fn find_by_fingerprint(
        &self,
        fingerprint: &str,
    ) -> Result<Option<NodeRecord>, RepositoryError>;
    /// Records that the node's agent holds a session and was heard from at `at`
    /// (a revoked node keeps its status and last-seen time). Returns the new
    /// status; [`RepositoryError::NotFound`] for an unknown node.
    async fn record_seen(&self, id: NodeId, at: Timestamp) -> Result<NodeStatus, RepositoryError>;
    /// Records that the node's session closed. Returns the new status;
    /// [`RepositoryError::NotFound`] for an unknown node.
    async fn record_disconnected(&self, id: NodeId) -> Result<NodeStatus, RepositoryError>;
    /// Records the agent version a node reported (in its `Hello`).
    /// [`RepositoryError::NotFound`] for an unknown node.
    async fn record_version(&self, id: NodeId, version: &str) -> Result<(), RepositoryError>;
    /// Marks every [`NodeStatus::Online`] node offline and returns how many.
    ///
    /// Called once at Control Plane startup, before any session is served:
    /// no node holds a session yet, so `online` rows were left by a previous
    /// process (a crash skips the offline transition).
    async fn reset_online(&self) -> Result<u64, RepositoryError>;
    /// Revokes a remote node: [`NodeStatus::Revoked`] is terminal, so every
    /// later connection of its agent is refused. Returns `false` if it was
    /// already revoked.
    ///
    /// [`RepositoryError::NotFound`] for an unknown node,
    /// [`RepositoryError::Conflict`] for the local node (it has no
    /// certificate to revoke).
    async fn revoke(&self, id: NodeId) -> Result<bool, RepositoryError>;
    /// Records a renewed certificate of a remote node: its current
    /// certificate becomes the previous one (still accepted until it expires,
    /// [`NodeRecord::authenticates`]) and `certificate` the current one, in one
    /// atomic update.
    ///
    /// [`RepositoryError::NotFound`] for an unknown node,
    /// [`RepositoryError::Conflict`] if the node is local or revoked, or if the
    /// certificate is taken.
    async fn renew_certificate(
        &self,
        id: NodeId,
        certificate: &NodeCertificate,
    ) -> Result<(), RepositoryError>;
    /// Replaces the tags of a node (the placement of tag-placed services
    /// follows them) and returns its record.
    ///
    /// [`RepositoryError::NotFound`] for an unknown node,
    /// [`RepositoryError::Conflict`] for a revoked node.
    async fn set_tags(
        &self,
        id: NodeId,
        tags: &BTreeSet<NodeTag>,
    ) -> Result<NodeRecord, RepositoryError>;
    /// Registers the node the Control Plane runs on (the single
    /// [`NodeRecord::local`] node) as online at `at`, running `version`:
    /// creates it named `name` the first time, otherwise renames it to `name`.
    ///
    /// In the same transaction, deployments recorded without a node (before
    /// the fleet existed) are assigned to it: until then every deployment ran
    /// on this node.
    ///
    /// [`RepositoryError::Conflict`] if another (remote) node already has the
    /// name.
    async fn register_local(
        &self,
        name: &NodeName,
        version: &str,
        at: Timestamp,
    ) -> Result<NodeRecord, RepositoryError>;
}

/// Stores the Priority Shedding state and policy override of this node (agent
/// side, a single record).
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait ShedStateRepository: Send + Sync {
    /// The persisted controller state, if any was ever saved.
    async fn load_state(&self) -> Result<Option<ShedSnapshot>, RepositoryError>;
    /// Replaces the persisted controller state.
    async fn save_state(&self, state: &ShedSnapshot) -> Result<(), RepositoryError>;
    /// The policy set through the API, overriding the configuration file.
    async fn load_policy(&self) -> Result<Option<ShedPolicy>, RepositoryError>;
    /// Stores (or, with `None`, clears) the policy override.
    async fn save_policy(&self, policy: Option<ShedPolicy>) -> Result<(), RepositoryError>;
}

/// Stores GitHub Apps, their installations, pending browser `state` values
/// and the delivery ids of accepted webhooks (plan 0009).
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait GithubRepository: Send + Sync {
    /// Records a newly connected app. GitHub app ids are unique.
    async fn insert_app(&self, app: &GithubApp) -> Result<(), RepositoryError>;
    /// Every app, oldest first.
    async fn list_apps(&self) -> Result<Vec<GithubApp>, RepositoryError>;
    /// One app.
    async fn get_app(&self, id: GithubAppId) -> Result<Option<GithubApp>, RepositoryError>;
    /// The app with GitHub's numeric id `app_id`.
    async fn find_app(&self, app_id: u64) -> Result<Option<GithubApp>, RepositoryError>;
    /// Forgets an app and its installations; `false` if it was unknown.
    async fn delete_app(&self, id: GithubAppId) -> Result<bool, RepositoryError>;
    /// Inserts or updates an installation (keeping its creation time).
    async fn upsert_installation(
        &self,
        installation: &GithubInstallation,
    ) -> Result<(), RepositoryError>;
    /// One installation.
    async fn get_installation(
        &self,
        id: u64,
    ) -> Result<Option<GithubInstallation>, RepositoryError>;
    /// The installations of an app, by account.
    async fn list_installations(
        &self,
        app: GithubAppId,
    ) -> Result<Vec<GithubInstallation>, RepositoryError>;
    /// Forgets an installation; `false` if it was unknown.
    async fn delete_installation(&self, id: u64) -> Result<bool, RepositoryError>;
    /// Records a pending `state`.
    async fn insert_state(&self, state: &GithubState) -> Result<(), RepositoryError>;
    /// Removes and returns the `state` with this hash (single use), whether
    /// or not it expired.
    async fn take_state(&self, hash: &[u8]) -> Result<Option<GithubState>, RepositoryError>;
    /// Records a webhook delivery id; `false` if it was already recorded.
    async fn record_delivery(&self, id: &str, at: Timestamp) -> Result<bool, RepositoryError>;
    /// Forgets a delivery id (its handling failed, so GitHub may retry it).
    async fn forget_delivery(&self, id: &str) -> Result<(), RepositoryError>;
    /// Forgets delivery ids recorded before `before` and states that expired
    /// before `now`; returns how many rows were removed.
    async fn purge(&self, before: Timestamp, now: Timestamp) -> Result<u64, RepositoryError>;
}

/// Stores the [`GitSource`] of services built from GitHub (one per service at
/// most; a service without one deploys images).
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait GitSourceRepository: Send + Sync {
    /// The source of a service, if it builds from Git.
    async fn get(&self, service: ServiceId) -> Result<Option<GitSource>, RepositoryError>;
    /// Sets (or replaces) the source of a service.
    async fn set(&self, service: ServiceId, source: &GitSource) -> Result<(), RepositoryError>;
    /// Removes the source of a service; `false` if it had none.
    async fn delete(&self, service: ServiceId) -> Result<bool, RepositoryError>;
    /// Every service built from the repository with GitHub id `repository_id`.
    async fn list_by_repository(
        &self,
        repository_id: u64,
    ) -> Result<Vec<(ServiceId, GitSource)>, RepositoryError>;
    /// `true` if a service uses the app.
    async fn uses_app(&self, app: GithubAppId) -> Result<bool, RepositoryError>;
}

/// Stores [`Build`]s and the stored tail of their logs.
#[cfg_attr(feature = "mocks", mockall::automock)]
#[async_trait]
pub trait BuildRepository: Send + Sync {
    /// Records a new build.
    async fn insert(&self, build: &Build) -> Result<(), RepositoryError>;
    /// Saves a build's state.
    async fn update(&self, build: &Build) -> Result<(), RepositoryError>;
    /// One build.
    async fn get(&self, id: BuildId) -> Result<Option<Build>, RepositoryError>;
    /// The last `limit` builds of a service, newest first.
    async fn list_by_service(
        &self,
        service: ServiceId,
        limit: usize,
    ) -> Result<Vec<Build>, RepositoryError>;
    /// The last `limit` builds of every service, newest first.
    async fn list_recent(&self, limit: usize) -> Result<Vec<Build>, RepositoryError>;
    /// Builds that are not finished (queued or running), oldest first.
    async fn list_unfinished(&self) -> Result<Vec<Build>, RepositoryError>;
    /// Replaces the stored log of a build.
    async fn set_log(&self, id: BuildId, log: &str) -> Result<(), RepositoryError>;
    /// The stored log of a build (empty when none was stored).
    async fn log(&self, id: BuildId) -> Result<String, RepositoryError>;
}
