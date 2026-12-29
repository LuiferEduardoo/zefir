//! Database backups: destinations, policies, the schedule, retention and
//! restores (`docs/backups.md`).
//!
//! The Control Plane decides and records; the node of the database runs each
//! job, moves its bytes and reports through the
//! [`BackupSink`](crate::backups::BackupSink).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde::Deserialize;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};
use zefir_agent::AgentError;
use zefir_domain::backup::{
    BackupDestination, BackupKey, BackupKind, BackupPolicy, BackupRecord, DEFAULT_KEEP,
    DatabaseAccess, DatabaseEngine, DatabaseIdent, DeleteBackup, DestinationRef, JobStatus,
    KeyParts, RestoreBackup, RunBackup, S3Access, S3Addressing, S3Location, SafetyTarget,
    StorageTarget, SuggestedAccess, suggest_access, validate_s3_secret,
};
use zefir_domain::ports::{ActiveBackup, BackupQuery};
use zefir_domain::{
    BackupDestinationId, BackupId, BackupPolicyId, DisplayName, EnvKey, NodeId, NodeName, Project,
    ProjectName, SecretValue, Service, ServiceName, ValidationError,
};

use super::placement::placed;
use super::{AppError, ControlPlane};
use crate::backups::{BackupPorts, BackupSink};
use crate::fleet::DirectoryEntry;

/// How often the schedule is checked.
pub const BACKUP_TICK: Duration = Duration::from_mins(1);

/// A deletion that failed is tried again every this many ticks.
const DELETE_RETRY_TICKS: u32 = 15;

/// Most backups listed at once.
pub const MAX_BACKUPS_LISTED: u32 = 500;

/// The backup feature of a [`ControlPlane`].
pub(super) struct Backups {
    ports: BackupPorts,
    sink: BackupSink,
    ticks: AtomicU32,
}

/// Body of `POST /backup-destinations` and `PUT /backup-destinations/{id}`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DestinationInput {
    /// Its name in lists.
    pub name: String,
    /// `https://host[:port]` of the S3-compatible service.
    pub endpoint: String,
    /// The region requests are signed for.
    pub region: String,
    /// The bucket.
    pub bucket: String,
    /// A folder inside the bucket.
    #[serde(default)]
    pub prefix: Option<String>,
    /// The access key id.
    pub access_key_id: String,
    /// The secret access key. In an update, absent keeps the stored one, as
    /// long as the endpoint, the bucket and the access key id stay the same.
    #[serde(default)]
    pub secret_access_key: Option<String>,
    /// `path` (default) or `virtual_host`.
    #[serde(default)]
    pub addressing: Option<String>,
}

impl std::fmt::Debug for DestinationInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DestinationInput")
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Body of `POST …/backup-policies` and `PUT /backup-policies/{id}`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyInput {
    /// `postgres`, `mysql`, `mariadb` or `mongodb`.
    pub engine: String,
    /// The database; only `MongoDB` may leave it out (every database).
    #[serde(default)]
    pub database: Option<String>,
    /// The user the dump tool signs in as.
    pub username: String,
    /// The secret of the service that holds its password.
    pub password_key: String,
    /// `local` (default) or the id of a destination.
    #[serde(default)]
    pub destination: Option<String>,
    /// `manual`, `daily HH:MM` or `weekly <day> HH:MM`, in UTC.
    pub schedule: String,
    /// Scheduled backups kept per node.
    #[serde(default)]
    pub keep: Option<u16>,
}

/// Body of `POST /backups/{id}/restore`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestoreInput {
    /// The service whose database is replaced, `project/service`.
    pub target: String,
    /// The same name again.
    pub confirm: String,
    /// Back up the current database first (default), and restore nothing if
    /// that fails.
    #[serde(default = "yes")]
    pub safety_backup: bool,
}

const fn yes() -> bool {
    true
}

/// A record of the history with the names the API shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupView {
    /// The record.
    pub record: BackupRecord,
    /// The name of its node, if it is still known.
    pub node: Option<NodeName>,
    /// The name of its S3 destination, unless deleted.
    pub destination: Option<String>,
}

/// Whether a node can take a backup command now.
enum Readiness {
    Ready,
    Offline,
    Unsupported(String),
}

fn non_empty(value: Option<&String>) -> Option<&str> {
    value.map(|v| v.trim()).filter(|v| !v.is_empty())
}

fn parse_access(input: &PolicyInput) -> Result<DatabaseAccess, ValidationError> {
    Ok(DatabaseAccess {
        engine: input.engine.parse()?,
        database: non_empty(input.database.as_ref())
            .map(DatabaseIdent::new)
            .transpose()?,
        username: DatabaseIdent::new(input.username.as_str())?,
        password_key: EnvKey::new(input.password_key.as_str())?,
    })
}

/// Refuses an engine that the image of the service contradicts: `MySQL` and
/// `MariaDB` dumps look alike until the day of the restore.
fn check_engine(engine: DatabaseEngine, service: &Service) -> Result<(), String> {
    match DatabaseEngine::of_image(&service.image) {
        Some(found) if found != engine => Err(format!(
            "service `{}` runs {}, not {}",
            service.name,
            found.display_name(),
            engine.display_name()
        )),
        _ => Ok(()),
    }
}

/// The unprefixed failure of a command, for the history of the job.
fn describe(err: &AppError) -> String {
    match err {
        AppError::Internal(details) => details.clone(),
        other => other.to_string(),
    }
}

impl ControlPlane {
    /// Enables backups over `ports`; `sink` records what nodes report.
    #[must_use]
    pub fn with_backups(mut self, ports: BackupPorts, sink: BackupSink) -> Self {
        self.backups = Some(Backups {
            ports,
            sink,
            ticks: AtomicU32::new(0),
        });
        self
    }

    fn backup_ports(&self) -> Result<&Backups, AppError> {
        self.backups
            .as_ref()
            .ok_or_else(|| AppError::Unavailable("backups are not enabled".to_owned()))
    }

    // --- Destinations --------------------------------------------------------------

    /// The S3-compatible destinations, by name (their secret stays sealed).
    ///
    /// # Errors
    ///
    /// A storage failure.
    pub async fn backup_destinations(&self) -> Result<Vec<BackupDestination>, AppError> {
        Ok(self.backup_ports()?.ports.destinations.list().await?)
    }

    async fn find_destination(
        &self,
        id: BackupDestinationId,
    ) -> Result<BackupDestination, AppError> {
        self.backup_ports()?
            .ports
            .destinations
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("backup destination `{id}`")))
    }

    fn seal_s3_secret(
        &self,
        id: BackupDestinationId,
        location: &S3Location,
        secret: String,
    ) -> Result<zefir_domain::SealedSecret, AppError> {
        let secret = SecretValue::new(secret);
        validate_s3_secret(&secret)?;
        Ok(self.cipher.seal(&secret, &location.associated_data(id))?)
    }

    async fn check_destination_name(
        &self,
        id: BackupDestinationId,
        name: &DisplayName,
    ) -> Result<(), AppError> {
        let taken = self
            .backup_destinations()
            .await?
            .iter()
            .any(|d| d.id != id && d.name == *name);
        if taken {
            return Err(AppError::Conflict(format!(
                "a backup destination named `{name}` already exists"
            )));
        }
        Ok(())
    }

    /// Adds an S3-compatible destination.
    ///
    /// # Errors
    ///
    /// `Invalid` fields or a missing secret, `Conflict` for a name in use.
    pub async fn create_backup_destination(
        &self,
        input: DestinationInput,
    ) -> Result<BackupDestination, AppError> {
        let ports = &self.backup_ports()?.ports;
        let id = BackupDestinationId::generate();
        let (name, location, secret) = parse_destination(input)?;
        let secret = secret
            .ok_or_else(|| AppError::BadRequest("the secret access key is required".to_owned()))?;
        self.check_destination_name(id, &name).await?;
        let now = self.clock.now();
        let destination = BackupDestination {
            id,
            name,
            sealed: self.seal_s3_secret(id, &location, secret)?,
            location,
            created_at: now,
            updated_at: now,
        };
        ports.destinations.insert(&destination).await?;
        info!(destination = %destination.id, name = %destination.name, "backup destination added");
        Ok(destination)
    }

    /// Changes a destination. The stored secret is kept only for the same
    /// endpoint, bucket and access key, so it can never be sent elsewhere.
    ///
    /// # Errors
    ///
    /// `NotFound`; `Invalid` fields; `BadRequest` when the secret must be
    /// entered again; `Conflict` for a name in use, or for another endpoint
    /// or bucket while backups are recorded in this one.
    pub async fn update_backup_destination(
        &self,
        id: BackupDestinationId,
        input: DestinationInput,
    ) -> Result<BackupDestination, AppError> {
        let ports = &self.backup_ports()?.ports;
        let current = self.find_destination(id).await?;
        let (name, location, secret) = parse_destination(input)?;
        self.check_destination_name(id, &name).await?;
        let moved = location.endpoint != current.location.endpoint
            || location.bucket != current.location.bucket;
        if moved && ports.destinations.holds_backups(id).await? {
            return Err(AppError::Conflict(format!(
                "backups are recorded in `{}`: add another destination instead of changing its \
                 endpoint or bucket",
                current.name
            )));
        }
        let sealed = match secret {
            Some(secret) => self.seal_s3_secret(id, &location, secret)?,
            None if location.shares_secret_with(&current.location) => current.sealed,
            None => {
                return Err(AppError::BadRequest(
                    "enter the secret access key again: the endpoint, the bucket or the access \
                     key id changed"
                        .to_owned(),
                ));
            }
        };
        let destination = BackupDestination {
            id,
            name,
            location,
            sealed,
            created_at: current.created_at,
            updated_at: self.clock.now(),
        };
        ports.destinations.update(&destination).await?;
        info!(destination = %id, "backup destination changed");
        Ok(destination)
    }

    /// Deletes a destination nothing uses.
    ///
    /// # Errors
    ///
    /// `NotFound`; `Conflict` while a policy writes to it or a recorded
    /// backup is in it.
    pub async fn delete_backup_destination(&self, id: BackupDestinationId) -> Result<(), AppError> {
        let ports = &self.backup_ports()?.ports;
        let destination = self.find_destination(id).await?;
        if !ports.destinations.delete_unused(id).await? {
            let name = destination.name;
            return Err(AppError::Conflict(
                if ports.destinations.holds_backups(id).await? {
                    format!("backups are recorded in `{name}`: delete or forget them first")
                } else {
                    format!("a backup policy writes to `{name}`")
                },
            ));
        }
        info!(destination = %id, "backup destination deleted");
        Ok(())
    }

    /// A destination with its credentials opened, for a command.
    async fn storage_target(&self, destination: DestinationRef) -> Result<StorageTarget, AppError> {
        let Some(id) = destination.s3_id() else {
            return Ok(StorageTarget::Local);
        };
        let destination = self.find_destination(id).await?;
        let secret_key = self
            .cipher
            .open(
                &destination.sealed,
                &destination.location.associated_data(id),
            )
            .map_err(|err| {
                AppError::Internal(format!(
                    "the secret of backup destination `{}` does not open: {err}",
                    destination.name
                ))
            })?;
        Ok(StorageTarget::S3(S3Access {
            id,
            location: destination.location,
            secret_key,
        }))
    }

    /// The prefix of the objects written to `destination`.
    async fn prefix(&self, destination: DestinationRef) -> Result<Option<String>, AppError> {
        match destination.s3_id() {
            None => Ok(None),
            Some(id) => Ok(self.find_destination(id).await?.location.prefix),
        }
    }

    // --- Policies ------------------------------------------------------------------

    /// The backup policies of a service, oldest first.
    ///
    /// # Errors
    ///
    /// `NotFound` service.
    pub async fn backup_policies(
        &self,
        project: &str,
        service: &str,
    ) -> Result<Vec<BackupPolicy>, AppError> {
        let ports = &self.backup_ports()?.ports;
        let (_, service) = self.find_service(project, service).await?;
        Ok(ports.policies.list_by_service(service.id).await?)
    }

    /// What a policy of this service would probably say, from its image and
    /// variables.
    ///
    /// # Errors
    ///
    /// `NotFound` service.
    pub async fn backup_suggestion(
        &self,
        project: &str,
        service: &str,
    ) -> Result<SuggestedAccess, AppError> {
        let (_, service) = self.find_service(project, service).await?;
        Ok(suggest_access(&service))
    }

    async fn find_policy(&self, id: BackupPolicyId) -> Result<BackupPolicy, AppError> {
        self.backup_ports()?
            .ports
            .policies
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("backup policy `{id}`")))
    }

    /// Reads the fields of `input` into `policy` and checks them against its
    /// service.
    async fn apply_policy(
        &self,
        policy: &mut BackupPolicy,
        input: &PolicyInput,
        service: &Service,
    ) -> Result<(), AppError> {
        policy.access = parse_access(input)?;
        policy.destination = match non_empty(input.destination.as_ref()) {
            None => DestinationRef::Local,
            Some(raw) => raw.parse()?,
        };
        policy.schedule = input.schedule.parse()?;
        policy.keep = input.keep.unwrap_or(DEFAULT_KEEP);
        policy.validate_for(service)?;
        check_engine(policy.access.engine, service).map_err(AppError::BadRequest)?;
        if let Some(id) = policy.destination.s3_id() {
            self.find_destination(id).await?;
        }
        Ok(())
    }

    /// Adds a backup policy to a service.
    ///
    /// # Errors
    ///
    /// `NotFound` service or destination, `Invalid` fields, `BadRequest` for
    /// an engine the image contradicts.
    pub async fn create_backup_policy(
        &self,
        project: &str,
        service: &str,
        input: &PolicyInput,
    ) -> Result<BackupPolicy, AppError> {
        let ports = &self.backup_ports()?.ports;
        let (_, service) = self.find_service(project, service).await?;
        let now = self.clock.now();
        let mut policy = BackupPolicy {
            id: BackupPolicyId::generate(),
            service_id: service.id,
            access: parse_access(input)?,
            destination: DestinationRef::Local,
            schedule: input.schedule.parse()?,
            keep: DEFAULT_KEEP,
            next_run_at: None,
            created_at: now,
            updated_at: now,
        };
        self.apply_policy(&mut policy, input, &service).await?;
        policy.reschedule(now);
        ports.policies.insert(&policy).await?;
        info!(policy = %policy.id, service = %service.name, schedule = %policy.schedule, "backup policy added");
        Ok(policy)
    }

    /// Replaces a backup policy. A lower `keep` deletes nothing until the
    /// next successful backup.
    ///
    /// # Errors
    ///
    /// Like [`Self::create_backup_policy`].
    pub async fn update_backup_policy(
        &self,
        id: BackupPolicyId,
        input: &PolicyInput,
    ) -> Result<BackupPolicy, AppError> {
        let ports = &self.backup_ports()?.ports;
        let mut policy = self.find_policy(id).await?;
        let (_, service) = self.service_of(&policy).await?;
        let schedule = policy.schedule;
        self.apply_policy(&mut policy, input, &service).await?;
        let now = self.clock.now();
        if policy.schedule != schedule {
            policy.reschedule(now);
        }
        policy.updated_at = now;
        ports.policies.update(&policy).await?;
        info!(policy = %id, "backup policy changed");
        Ok(policy)
    }

    /// Deletes a backup policy; its backups stay.
    ///
    /// # Errors
    ///
    /// `NotFound`.
    pub async fn delete_backup_policy(&self, id: BackupPolicyId) -> Result<(), AppError> {
        if !self.backup_ports()?.ports.policies.delete(id).await? {
            return Err(AppError::NotFound(format!("backup policy `{id}`")));
        }
        info!(policy = %id, "backup policy deleted");
        Ok(())
    }

    async fn service_of(&self, policy: &BackupPolicy) -> Result<(Project, Service), AppError> {
        self.service_by_id(policy.service_id).await
    }

    async fn service_by_id(
        &self,
        id: zefir_domain::ServiceId,
    ) -> Result<(Project, Service), AppError> {
        let service = self
            .repos
            .services
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("service `{id}`")))?;
        let project = self
            .repos
            .projects
            .get(service.project_id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("project `{}`", service.project_id)))?;
        Ok((project, service))
    }

    // --- History -------------------------------------------------------------------

    async fn views(&self, records: Vec<BackupRecord>) -> Result<Vec<BackupView>, AppError> {
        let destinations = self.backup_destinations().await?;
        let nodes: HashMap<NodeId, NodeName> = self
            .repos
            .nodes
            .list()
            .await?
            .into_iter()
            .map(|record| (record.node.id, record.node.name))
            .collect();
        Ok(records
            .into_iter()
            .map(|record| BackupView {
                node: nodes.get(&record.node_id).cloned(),
                destination: crate::backups::destination_name(record.destination, &destinations),
                record,
            })
            .collect())
    }

    async fn view(&self, record: BackupRecord) -> Result<BackupView, AppError> {
        self.views(vec![record])
            .await?
            .pop()
            .ok_or_else(|| AppError::Internal("no view of a backup".to_owned()))
    }

    /// Backups and restores, newest first, of everything or of one project or
    /// service. Names are matched as recorded: those of deleted services work.
    ///
    /// # Errors
    ///
    /// `Invalid` names.
    pub async fn backups(
        &self,
        project: Option<&str>,
        service: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<BackupView>, AppError> {
        let query = BackupQuery {
            project: project.map(ProjectName::new).transpose()?,
            service: service.map(ServiceName::new).transpose()?,
            limit: limit.unwrap_or(100).clamp(1, MAX_BACKUPS_LISTED),
        };
        let records = self.backup_ports()?.ports.records.list(&query).await?;
        self.views(records).await
    }

    async fn find_backup(&self, id: BackupId) -> Result<BackupRecord, AppError> {
        self.backup_ports()?
            .ports
            .records
            .get(id)
            .await?
            .ok_or_else(|| AppError::NotFound(format!("backup `{id}`")))
    }

    /// One backup or restore.
    ///
    /// # Errors
    ///
    /// `NotFound`.
    pub async fn backup(&self, id: BackupId) -> Result<BackupView, AppError> {
        let record = self.find_backup(id).await?;
        self.view(record).await
    }

    // --- Running -------------------------------------------------------------------

    fn readiness(node: &DirectoryEntry) -> Readiness {
        if node.agent.supports_backups() {
            return Readiness::Ready;
        }
        if node.agent.is_connected() {
            Readiness::Unsupported(format!(
                "the agent of node `{}` cannot back up databases: update it",
                node.name
            ))
        } else {
            Readiness::Offline
        }
    }

    /// The node, if it can take a backup command now.
    async fn ready_node(&self, id: NodeId) -> Result<DirectoryEntry, AppError> {
        let node = self.entry(id, &self.node_views().await?)?;
        match Self::readiness(&node) {
            Readiness::Ready => Ok(node),
            Readiness::Offline => Err(AppError::Unavailable(format!(
                "node `{}` is offline",
                node.name
            ))),
            Readiness::Unsupported(reason) => Err(AppError::Conflict(reason)),
        }
    }

    fn backup_record(
        &self,
        kind: BackupKind,
        policy: &BackupPolicy,
        names: (&Project, &Service),
        node: NodeId,
        prefix: Option<&str>,
    ) -> Result<BackupRecord, AppError> {
        let id = BackupId::generate();
        let now = self.clock.now();
        let (project, service) = names;
        Ok(BackupRecord {
            id,
            kind,
            policy_id: Some(policy.id),
            service_id: service.id,
            project: project.name.clone(),
            service: service.name.clone(),
            node_id: node,
            access: policy.access.clone(),
            destination: policy.destination,
            key: BackupKey::for_backup(KeyParts {
                prefix,
                project: &project.name,
                service: &service.name,
                access: &policy.access,
                at: now,
                id,
            })?,
            status: JobStatus::Queued,
            phase: None,
            size: None,
            sha256: None,
            error: None,
            source_id: None,
            requested_by: None,
            created_at: now,
            dispatched_at: None,
            started_at: None,
            finished_at: None,
            delete_requested_at: None,
            delete_error: None,
        })
    }

    /// Backs up now, on every node the service runs on.
    ///
    /// # Errors
    ///
    /// `NotFound` policy; `Unavailable` when a node is offline; `Conflict`
    /// when an agent is too old or a job of the service is running on every
    /// node.
    pub async fn run_backup_policy(
        &self,
        id: BackupPolicyId,
        requested_by: Option<String>,
    ) -> Result<Vec<BackupView>, AppError> {
        let Backups { ports, sink, .. } = self.backup_ports()?;
        let policy = self.find_policy(id).await?;
        let (project, service) = self.service_of(&policy).await?;
        policy.validate_for(&service)?;
        let prefix = self.prefix(policy.destination).await?;
        let mut nodes = Vec::new();
        for node in placed(&service, &self.node_views().await?)? {
            nodes.push(self.ready_node(node).await?);
        }
        let mut started = Vec::new();
        for node in nodes {
            let mut record = self.backup_record(
                BackupKind::Manual,
                &policy,
                (&project, &service),
                node.id,
                prefix.as_deref(),
            )?;
            record.requested_by.clone_from(&requested_by);
            if !ports.records.insert(&record).await? {
                continue;
            }
            info!(backup = %record.id, service = %service.name, node = %node.name, "backup requested");
            sink.announce(&record, &node.name);
            self.send_backup(&node, &record).await?;
            started.push(self.find_backup(record.id).await?);
        }
        if started.is_empty() {
            return Err(busy(&service));
        }
        self.views(started).await
    }

    /// Sends a backup to its node. An answer that never came leaves it queued:
    /// the schedule loop sends it again, which starts no second job.
    async fn send_backup(
        &self,
        node: &DirectoryEntry,
        record: &BackupRecord,
    ) -> Result<(), AppError> {
        let Backups { ports, sink, .. } = self.backup_ports()?;
        let sent = async {
            let (project, service) = self.service_by_id(record.service_id).await?;
            let definition = self.definition(project, service).await?;
            let run = RunBackup {
                id: record.id,
                access: record.access.clone(),
                key: record.key.clone(),
                target: self.storage_target(record.destination).await?,
                previous_size: match record.policy_id {
                    Some(policy) => ports
                        .records
                        .successes(policy)
                        .await?
                        .iter()
                        .find(|r| r.node_id == record.node_id)
                        .and_then(|r| r.size),
                    None => None,
                },
            };
            Ok::<_, AppError>(node.agent.run_backup(definition, run).await)
        };
        match sent.await {
            Ok(Ok(())) => {
                ports
                    .records
                    .mark_dispatched(record.id, self.clock.now())
                    .await?;
            }
            Ok(Err(err @ (AgentError::Offline(_) | AgentError::Unavailable(_)))) => {
                warn!(backup = %record.id, node = %node.name, error = %err, "backup not delivered yet");
            }
            Ok(Err(err)) => {
                sink.fail(record, Some(&node.name), &err.to_string())
                    .await?;
            }
            Err(err) => {
                sink.fail(record, Some(&node.name), &describe(&err)).await?;
            }
        }
        Ok(())
    }

    // --- Restore -------------------------------------------------------------------

    /// How to sign in to the target of a restore: its own policy, else what
    /// its image suggests, else what the backup recorded.
    async fn restore_access(
        &self,
        backup: &BackupRecord,
        service: &Service,
    ) -> Result<DatabaseAccess, AppError> {
        let engine = backup.access.engine;
        check_engine(engine, service).map_err(AppError::Conflict)?;
        let policies: Vec<BackupPolicy> = self
            .backup_ports()?
            .ports
            .policies
            .list_by_service(service.id)
            .await?
            .into_iter()
            .filter(|p| p.access.engine == engine)
            .collect();
        let original = service.id == backup.service_id;
        if DatabaseEngine::of_image(&service.image).is_none() && policies.is_empty() && !original {
            return Err(AppError::Conflict(format!(
                "cannot tell the database engine of service `{}` from its image: add a backup \
                 policy to it first",
                service.name
            )));
        }
        let access = |username: DatabaseIdent, password_key: EnvKey| DatabaseAccess {
            engine,
            database: backup.access.database.clone(),
            username,
            password_key,
        };
        let from_policy = policies
            .iter()
            .find(|p| p.access.database == backup.access.database)
            .or_else(|| policies.first())
            .map(|p| access(p.access.username.clone(), p.access.password_key.clone()));
        let recorded = Some(access(
            backup.access.username.clone(),
            backup.access.password_key.clone(),
        ));
        let suggestion = suggest_access(service);
        let suggested = suggestion
            .username
            .zip(suggestion.password_key)
            .map(|(username, key)| access(username, key));
        let fallbacks = if original {
            [recorded, suggested]
        } else {
            [suggested, recorded]
        };
        std::iter::once(from_policy)
            .chain(fallbacks)
            .flatten()
            .find(|access| access.validate_for(service).is_ok())
            .ok_or_else(|| {
                AppError::Conflict(format!(
                    "cannot tell the user and password of the database of service `{}`: add a \
                     backup policy to it first",
                    service.name
                ))
            })
    }

    /// The node a restore into `service` runs on.
    async fn restore_node(
        &self,
        backup: &BackupRecord,
        service: &Service,
    ) -> Result<DirectoryEntry, AppError> {
        let nodes = placed(service, &self.node_views().await?)?;
        if nodes.contains(&backup.node_id) {
            return self.ready_node(backup.node_id).await;
        }
        if backup.destination == DestinationRef::Local {
            return Err(AppError::Conflict(format!(
                "this backup is on the disk of a node where service `{}` does not run",
                service.name
            )));
        }
        match nodes.as_slice() {
            [node] => self.ready_node(*node).await,
            _ => Err(AppError::Conflict(format!(
                "service `{}` runs on several nodes and none of them made this backup",
                service.name
            ))),
        }
    }

    /// Replaces the database of the target service with a backup.
    ///
    /// # Errors
    ///
    /// `NotFound` backup or service; `BadRequest` unless `confirm` repeats
    /// `target`; `Conflict` for a backup that cannot be restored there or while
    /// a job of the service runs; `Unavailable` when its node is offline.
    pub async fn restore_backup(
        &self,
        id: BackupId,
        input: &RestoreInput,
        requested_by: Option<String>,
    ) -> Result<BackupView, AppError> {
        let Backups { ports, sink, .. } = self.backup_ports()?;
        let backup = self.find_backup(id).await?;
        if input.confirm != input.target {
            return Err(AppError::BadRequest(
                "confirm must repeat the target service exactly".to_owned(),
            ));
        }
        let (project, service) = input.target.split_once('/').ok_or_else(|| {
            AppError::BadRequest("the target must be written project/service".to_owned())
        })?;
        let (project, service) = self.find_service(project, service).await?;
        let object = backup
            .is_restorable()
            .then(|| backup.object())
            .flatten()
            .ok_or_else(|| {
                AppError::Conflict("only a successful backup can be restored".to_owned())
            })?;
        let access = self.restore_access(&backup, &service).await?;
        let node = self.restore_node(&backup, &service).await?;
        let source = self.storage_target(backup.destination).await?;
        let prefix = self.prefix(backup.destination).await?;

        let now = self.clock.now();
        let job = BackupId::generate();
        let safety = if input.safety_backup {
            let id = BackupId::generate();
            Some(SafetyTarget {
                id,
                key: BackupKey::for_backup(KeyParts {
                    prefix: prefix.as_deref(),
                    project: &project.name,
                    service: &service.name,
                    access: &access,
                    at: now,
                    id,
                })?,
            })
        } else {
            None
        };
        let record = BackupRecord {
            id: job,
            kind: BackupKind::Restore,
            policy_id: None,
            service_id: service.id,
            project: project.name.clone(),
            service: service.name.clone(),
            node_id: node.id,
            access: access.clone(),
            destination: backup.destination,
            key: backup.key.clone(),
            status: JobStatus::Queued,
            phase: None,
            size: None,
            sha256: None,
            error: None,
            source_id: Some(backup.id),
            requested_by,
            created_at: now,
            // Never sent again: a restore must not happen by surprise after
            // its request seemed to fail.
            dispatched_at: Some(now),
            started_at: None,
            finished_at: None,
            delete_requested_at: None,
            delete_error: None,
        };
        let definition = self.definition(project, service.clone()).await?;
        if !ports.records.insert(&record).await? {
            return Err(busy(&service));
        }
        info!(restore = %job, backup = %backup.id, service = %service.name, node = %node.name, "restore requested");
        sink.announce(&record, &node.name);
        let restore = RestoreBackup {
            id: job,
            access,
            object,
            source,
            safety,
        };
        match node.agent.restore_backup(definition, restore).await {
            Ok(()) => {}
            Err(err @ AgentError::Offline(_)) => {
                // It never left: nothing happened, so nothing is recorded.
                ports.records.delete(job).await?;
                return Err(err.into());
            }
            Err(err @ AgentError::Unavailable(_)) => {
                warn!(restore = %job, error = %err, "no answer to a restore yet");
            }
            Err(err) => {
                sink.fail(&record, Some(&node.name), &err.to_string())
                    .await?;
            }
        }
        self.backup(job).await
    }

    // --- Deletion ------------------------------------------------------------------

    /// Deletes a backup and its object, or with `forget` only its record.
    /// Returns the record when its object could not be deleted yet; the
    /// deletion is tried again by the schedule loop.
    ///
    /// # Errors
    ///
    /// `NotFound`; `Conflict` while it runs or is being restored.
    pub async fn delete_backup(
        &self,
        id: BackupId,
        forget: bool,
    ) -> Result<Option<BackupView>, AppError> {
        let ports = &self.backup_ports()?.ports;
        let record = self.find_backup(id).await?;
        if !record.status.is_terminal() {
            return Err(AppError::Conflict("this job is still running".to_owned()));
        }
        if sources(&ports.records.active().await?).contains(&id) {
            return Err(AppError::Conflict(
                "this backup is being restored".to_owned(),
            ));
        }
        if forget || record.object().is_none() {
            ports.records.delete(id).await?;
            info!(backup = %id, forget, "backup forgotten");
            return Ok(None);
        }
        ports.records.request_delete(id, self.clock.now()).await?;
        if self.delete_object(&record).await? {
            return Ok(None);
        }
        Ok(Some(self.backup(id).await?))
    }

    /// The node that deletes the object of `record`.
    fn deleting_node(&self, record: &BackupRecord) -> Result<DirectoryEntry, String> {
        let own = self.fleet.get(record.node_id);
        let ready = |node: &DirectoryEntry| matches!(Self::readiness(node), Readiness::Ready);
        if record.destination == DestinationRef::Local {
            let Some(own) = own else {
                return Err(
                    "its node is no longer part of the fleet: forget this backup instead"
                        .to_owned(),
                );
            };
            return if ready(&own) {
                Ok(own)
            } else {
                Err(format!("node `{}` is offline", own.name))
            };
        }
        own.into_iter()
            .chain(self.fleet.list())
            .find(ready)
            .ok_or_else(|| "no node can delete it now".to_owned())
    }

    /// Deletes the object of a backup, then its record. `false` when it
    /// failed: the reason is recorded and shown.
    async fn delete_object(&self, record: &BackupRecord) -> Result<bool, AppError> {
        let ports = &self.backup_ports()?.ports;
        let outcome = match self.deleting_node(record) {
            Err(reason) => Err(reason),
            Ok(node) => match self.storage_target(record.destination).await {
                Err(err) => Err(describe(&err)),
                Ok(target) => node
                    .agent
                    .delete_backup(DeleteBackup {
                        key: record.key.clone(),
                        target,
                    })
                    .await
                    .map_err(|err| err.to_string()),
            },
        };
        if let Err(reason) = outcome {
            warn!(backup = %record.id, reason, "cannot delete a backup yet");
            ports.records.set_delete_error(record.id, &reason).await?;
            return Ok(false);
        }
        ports.records.delete(record.id).await?;
        info!(backup = %record.id, "backup deleted");
        Ok(true)
    }

    // --- Schedule ------------------------------------------------------------------

    /// One pass of the schedule: gives up on lost jobs, starts the policies
    /// that are due, sends what is waiting for its node and deletes expired
    /// backups. A failing step is logged and does not stop the others.
    pub async fn backup_tick(&self) {
        let Some(backups) = &self.backups else {
            return;
        };
        for (step, result) in [
            ("give up on lost jobs", self.fail_overdue(backups).await),
            ("start due policies", self.start_due(backups).await),
            ("send waiting backups", self.send_waiting(backups).await),
            (
                "delete expired backups",
                self.delete_requested(backups).await,
            ),
        ] {
            if let Err(err) = result {
                warn!(step, error = %describe(&err), "backup schedule");
            }
        }
    }

    async fn node_name(&self, id: NodeId) -> Option<NodeName> {
        match self.repos.nodes.list().await {
            Ok(nodes) => nodes
                .into_iter()
                .find(|n| n.node.id == id)
                .map(|n| n.node.name),
            Err(_) => None,
        }
    }

    async fn fail_overdue(&self, backups: &Backups) -> Result<(), AppError> {
        let now = self.clock.now();
        for ActiveBackup {
            record,
            last_report,
        } in backups.ports.records.active().await?
        {
            if let Some(reason) = record.overdue(last_report, now) {
                let name = self.node_name(record.node_id).await;
                backups.sink.fail(&record, name.as_ref(), reason).await?;
            }
        }
        Ok(())
    }

    async fn start_due(&self, backups: &Backups) -> Result<(), AppError> {
        let now = self.clock.now();
        for policy in backups.ports.policies.due(now).await? {
            match self.start_scheduled(backups, &policy).await {
                Ok(true) => {
                    // From now, not from the missed time: after downtime a
                    // missed run happens once.
                    backups
                        .ports
                        .policies
                        .reschedule(&policy, policy.schedule.next_after(now))
                        .await?;
                }
                Ok(false) => {}
                Err(err) => {
                    warn!(policy = %policy.id, error = %describe(&err), "cannot start a scheduled backup");
                }
            }
        }
        Ok(())
    }

    /// Records the run of a due policy on each of its nodes. `false` when it
    /// waits for a job of another policy of the service to end.
    async fn start_scheduled(
        &self,
        backups: &Backups,
        policy: &BackupPolicy,
    ) -> Result<bool, AppError> {
        let Backups { ports, sink, .. } = backups;
        let (project, service) = self.service_of(policy).await?;
        let names = (&project, &service);
        let prefix = self.prefix(policy.destination).await?;
        let prefix = prefix.as_deref();
        let nodes = match placed(&service, &self.node_views().await?) {
            Ok(nodes) => nodes,
            Err(err) => {
                // No node to record it on; the alert is the trace it leaves.
                let mut record = self.backup_record(
                    BackupKind::Scheduled,
                    policy,
                    names,
                    NodeId::generate(),
                    prefix,
                )?;
                record.fail(err.to_string(), self.clock.now());
                sink.failed(&record, None).await;
                return Ok(true);
            }
        };
        let active = ports.records.active().await?;
        let running = |node: NodeId| {
            active
                .iter()
                .map(|a| &a.record)
                .find(|r| r.service_id == service.id && r.node_id == node)
        };
        if nodes
            .iter()
            .filter_map(|node| running(*node))
            .any(|job| job.policy_id != Some(policy.id))
        {
            return Ok(false);
        }
        for node in nodes {
            let mut record =
                self.backup_record(BackupKind::Scheduled, policy, names, node, prefix)?;
            let name = self.node_name(node).await;
            if running(node).is_none() && ports.records.insert(&record).await? {
                info!(backup = %record.id, policy = %policy.id, service = %service.name, "scheduled backup due");
                if let Some(name) = &name {
                    sink.announce(&record, name);
                }
                continue;
            }
            record.fail(
                "skipped: the previous backup of this policy is still running",
                self.clock.now(),
            );
            ports.records.insert(&record).await?;
            sink.failed(&record, name.as_ref()).await;
        }
        Ok(true)
    }

    async fn send_waiting(&self, backups: &Backups) -> Result<(), AppError> {
        for ActiveBackup { record, .. } in backups.ports.records.active().await? {
            if record.dispatched_at.is_some() {
                continue;
            }
            let Some(node) = self.fleet.get(record.node_id) else {
                continue;
            };
            match Self::readiness(&node) {
                Readiness::Ready => self.send_backup(&node, &record).await?,
                Readiness::Offline => {}
                Readiness::Unsupported(reason) => {
                    backups
                        .sink
                        .fail(&record, Some(&node.name), &reason)
                        .await?;
                }
            }
        }
        Ok(())
    }

    async fn delete_requested(&self, backups: &Backups) -> Result<(), AppError> {
        let retry = backups
            .ticks
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(DELETE_RETRY_TICKS);
        let pending = backups.ports.records.pending_deletes().await?;
        if pending.is_empty() {
            return Ok(());
        }
        let restoring = sources(&backups.ports.records.active().await?);
        for record in pending {
            if restoring.contains(&record.id) || (record.delete_error.is_some() && !retry) {
                continue;
            }
            self.delete_object(&record).await?;
        }
        Ok(())
    }

    /// Runs [`Self::backup_tick`] now and every [`BACKUP_TICK`] until
    /// `shutdown`.
    pub async fn run_backups(self: Arc<Self>, shutdown: CancellationToken) {
        let mut interval = tokio::time::interval(BACKUP_TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = shutdown.cancelled() => return,
                _ = interval.tick() => {}
            }
            tokio::select! {
                () = shutdown.cancelled() => return,
                () = self.backup_tick() => {}
            }
        }
    }
}

fn busy(service: &Service) -> AppError {
    AppError::Conflict(format!(
        "a backup or restore of service `{}` is already running",
        service.name
    ))
}

/// The backups being restored right now.
fn sources(active: &[ActiveBackup]) -> HashSet<BackupId> {
    active.iter().filter_map(|a| a.record.source_id).collect()
}

fn parse_destination(
    input: DestinationInput,
) -> Result<(DisplayName, S3Location, Option<String>), ValidationError> {
    let addressing: S3Addressing = match non_empty(input.addressing.as_ref()) {
        Some(raw) => raw.parse()?,
        None => S3Addressing::default(),
    };
    let location = S3Location {
        endpoint: input.endpoint,
        region: input.region,
        bucket: input.bucket,
        prefix: input.prefix,
        access_key_id: input.access_key_id,
        addressing,
    }
    .normalized()?;
    let secret = input.secret_access_key.filter(|s| !s.is_empty());
    Ok((DisplayName::new(input.name)?, location, secret))
}
