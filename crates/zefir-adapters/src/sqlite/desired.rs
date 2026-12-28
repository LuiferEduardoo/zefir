//! SQLite repository for a remote agent's desired state (agent database,
//! `desired_services` and `secrets_cache`).
//!
//! Each service's definition is stored as JSON (through private DTOs) next to its
//! revision. Secrets arrive in plaintext and are sealed with the node key before
//! they are written; only the key id, nonce and ciphertext are stored.

use std::collections::BTreeMap;
use std::fmt;
use std::num::{NonZeroU16, NonZeroU32};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnection, SqlitePool, SqliteRow};
use zefir_domain::ports::{Clock, DesiredStateRepository, RepositoryError, SecretCipher};
use zefir_domain::{
    CachedService, DesiredService, DesiredSnapshot, DesiredSpec, EnvKey, EnvVars, Exposure,
    ProbeKind, ProbeSpec, Project, SealedSecret, Secret, SecretId, SecretRef, SecretScope, Service,
    ServiceDomain, ServiceId, Timestamp,
};

use super::rows::{corrupt, get, map_err, millis, parse, timestamp};
use super::volumes::VolumeDto;

const SPEC: &str = "desired_services.spec";

fn field<T>(raw: &str) -> Result<T, RepositoryError>
where
    T: std::str::FromStr,
    T::Err: std::fmt::Display,
{
    raw.parse().map_err(|e| corrupt(SPEC, e))
}

fn duration(ms: i64) -> Result<Duration, RepositoryError> {
    u64::try_from(ms)
        .map(Duration::from_millis)
        .map_err(|e| corrupt(SPEC, e))
}

// ---------------------------------------------------------------------------
// Spec DTOs
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct ProjectDto {
    id: String,
    name: String,
    internal_network: bool,
    created_at: i64,
}

#[derive(Serialize, Deserialize)]
struct ProbeDto {
    /// `None` for a TCP probe, the request path for an HTTP probe.
    http_path: Option<String>,
    port: Option<u16>,
    interval_ms: i64,
    timeout_ms: i64,
    healthy_threshold: u32,
    unhealthy_threshold: u32,
}

#[derive(Serialize, Deserialize)]
struct ServiceDto {
    id: String,
    project_id: String,
    name: String,
    image: String,
    tier: String,
    /// `None` for an internal service, the HTTP port for a public one.
    public_port: Option<u16>,
    env: BTreeMap<String, String>,
    secrets: Vec<String>,
    probe: Option<ProbeDto>,
    /// Absent in specs stored before volumes existed.
    #[serde(default)]
    volumes: Vec<VolumeDto>,
    /// Absent in specs stored before deploy strategies existed.
    #[serde(default)]
    deploy_strategy: Option<String>,
    migrate_cmd: Option<Vec<String>>,
    /// Absent in specs stored before service commands existed.
    #[serde(default)]
    command: Option<Vec<String>>,
    stop_grace_ms: i64,
    desired_state: String,
    shed: bool,
    created_at: i64,
    updated_at: i64,
}

#[derive(Serialize, Deserialize)]
struct DomainDto {
    id: String,
    hostname: String,
    created_at: i64,
}

/// A domain with a path.
#[derive(Serialize, Deserialize)]
struct PathDomainDto {
    id: String,
    hostname: String,
    path: String,
    created_at: i64,
}

#[derive(Serialize, Deserialize)]
struct SpecDto {
    project: ProjectDto,
    service: ServiceDto,
    /// Domains for whole hosts.
    domains: Vec<DomainDto>,
    /// Domains with a path, apart so that an older agent reading this file (after
    /// a downgrade) ignores them instead of routing the whole host. Absent in
    /// specs stored before paths existed.
    #[serde(default)]
    path_domains: Vec<PathDomainDto>,
}

fn probe_dto(probe: &ProbeSpec) -> Result<ProbeDto, RepositoryError> {
    Ok(ProbeDto {
        http_path: match &probe.kind {
            ProbeKind::Http { path } => Some(path.clone()),
            ProbeKind::Tcp => None,
        },
        port: probe.port.map(NonZeroU16::get),
        interval_ms: millis(probe.interval)?,
        timeout_ms: millis(probe.timeout)?,
        healthy_threshold: probe.healthy_threshold.get(),
        unhealthy_threshold: probe.unhealthy_threshold.get(),
    })
}

fn threshold(value: u32) -> Result<NonZeroU32, RepositoryError> {
    NonZeroU32::new(value).ok_or_else(|| corrupt(SPEC, "a probe threshold is zero"))
}

fn probe_from(dto: ProbeDto) -> Result<ProbeSpec, RepositoryError> {
    Ok(ProbeSpec {
        kind: dto
            .http_path
            .map_or(ProbeKind::Tcp, |path| ProbeKind::Http { path }),
        port: dto
            .port
            .map(|p| NonZeroU16::new(p).ok_or_else(|| corrupt(SPEC, "probe port is zero")))
            .transpose()?,
        interval: duration(dto.interval_ms)?,
        timeout: duration(dto.timeout_ms)?,
        healthy_threshold: threshold(dto.healthy_threshold)?,
        unhealthy_threshold: threshold(dto.unhealthy_threshold)?,
    })
}

fn spec_json(spec: &DesiredSpec) -> Result<String, RepositoryError> {
    let s = &spec.service;
    let dto = SpecDto {
        project: ProjectDto {
            id: spec.project.id.to_string(),
            name: spec.project.name.to_string(),
            internal_network: spec.project.internal_network,
            created_at: spec.project.created_at.as_millis(),
        },
        service: ServiceDto {
            id: s.id.to_string(),
            project_id: s.project_id.to_string(),
            name: s.name.to_string(),
            image: s.image.as_str().to_owned(),
            tier: s.tier.as_str().to_owned(),
            public_port: s.exposure.port().map(NonZeroU16::get),
            env: s
                .env
                .iter()
                .map(|(k, v)| (k.as_str().to_owned(), v.to_owned()))
                .collect(),
            secrets: s
                .secrets
                .iter()
                .map(|r| r.key.as_str().to_owned())
                .collect(),
            probe: s.probe.as_ref().map(probe_dto).transpose()?,
            volumes: s.volumes.iter().map(VolumeDto::from).collect(),
            deploy_strategy: Some(s.deploy_strategy.as_str().to_owned()),
            migrate_cmd: s.migrate_cmd.clone(),
            command: s.command.clone(),
            stop_grace_ms: millis(s.stop_grace)?,
            desired_state: s.desired_state.as_str().to_owned(),
            shed: s.shed,
            created_at: s.created_at.as_millis(),
            updated_at: s.updated_at.as_millis(),
        },
        domains: spec
            .domains
            .iter()
            .filter(|d| d.path.is_none())
            .map(|d| DomainDto {
                id: d.id.to_string(),
                hostname: d.hostname.as_str().to_owned(),
                created_at: d.created_at.as_millis(),
            })
            .collect(),
        path_domains: spec
            .domains
            .iter()
            .filter_map(|d| {
                Some(PathDomainDto {
                    id: d.id.to_string(),
                    hostname: d.hostname.as_str().to_owned(),
                    path: d.path.as_ref()?.to_string(),
                    created_at: d.created_at.as_millis(),
                })
            })
            .collect(),
    };
    serde_json::to_string(&dto).map_err(|e| corrupt(SPEC, e))
}

fn spec_from(json: &str, revision: i64) -> Result<DesiredSpec, RepositoryError> {
    let dto: SpecDto = serde_json::from_str(json).map_err(|e| corrupt(SPEC, e))?;
    let p = dto.project;
    let project = Project {
        id: field(&p.id)?,
        name: field(&p.name)?,
        // The display name is Control Plane metadata; agents never see it.
        display_name: None,
        internal_network: p.internal_network,
        created_at: Timestamp::from_millis(p.created_at),
    };
    let s = dto.service;
    let exposure = match s.public_port {
        None => Exposure::Internal,
        Some(port) => Exposure::Public {
            port: NonZeroU16::new(port).ok_or_else(|| corrupt(SPEC, "public port is zero"))?,
        },
    };
    let service = Service {
        id: field(&s.id)?,
        project_id: field(&s.project_id)?,
        name: field(&s.name)?,
        image: field(&s.image)?,
        tier: field(&s.tier)?,
        exposure,
        env: s
            .env
            .into_iter()
            .map(|(k, v)| Ok((field::<EnvKey>(&k)?, v)))
            .collect::<Result<EnvVars, RepositoryError>>()?,
        secrets: s
            .secrets
            .iter()
            .map(|k| Ok(SecretRef { key: field(k)? }))
            .collect::<Result<_, RepositoryError>>()?,
        volumes: s
            .volumes
            .into_iter()
            .map(|v| v.into_volume(SPEC))
            .collect::<Result<_, _>>()?,
        deploy_strategy: s
            .deploy_strategy
            .as_deref()
            .map(field)
            .transpose()?
            .unwrap_or_default(),
        probe: s.probe.map(probe_from).transpose()?,
        migrate_cmd: s.migrate_cmd,
        command: s.command,
        stop_grace: duration(s.stop_grace_ms)?,
        desired_state: field(&s.desired_state)?,
        shed: s.shed,
        placement: None,
        connection: None,
        created_at: Timestamp::from_millis(s.created_at),
        updated_at: Timestamp::from_millis(s.updated_at),
    };
    let hosts = dto.domains.into_iter().map(|d| {
        Ok(ServiceDomain {
            id: field(&d.id)?,
            service_id: service.id,
            hostname: field(&d.hostname)?,
            path: None,
            created_at: Timestamp::from_millis(d.created_at),
        })
    });
    let paths = dto.path_domains.into_iter().map(|d| {
        Ok(ServiceDomain {
            id: field(&d.id)?,
            service_id: service.id,
            hostname: field(&d.hostname)?,
            path: Some(field(&d.path)?),
            created_at: Timestamp::from_millis(d.created_at),
        })
    });
    let domains = hosts.chain(paths).collect::<Result<_, RepositoryError>>()?;
    Ok(DesiredSpec {
        project,
        service,
        domains,
        revision,
    })
}

// ---------------------------------------------------------------------------
// Repository
// ---------------------------------------------------------------------------

/// The `secrets_cache.scope` value of a scope (the id is the service's or its
/// project's, read from the stored spec).
const fn scope_column(scope: SecretScope) -> &'static str {
    match scope {
        SecretScope::Project(_) => "project",
        SecretScope::Service(_) => "service",
    }
}

/// A service ready to be written: its JSON definition and its sealed secrets.
struct SealedService {
    id: ServiceId,
    project_name: String,
    service_name: String,
    spec: String,
    revision: i64,
    secrets: Vec<(SecretScope, EnvKey, SealedSecret)>,
}

/// [`DesiredStateRepository`] backed by the agent database.
///
/// Plaintext secrets are sealed with the node key (`cipher`) before they reach the
/// database; the associated data is [`SecretScope::associated_data`], as for the
/// Control Plane's secrets, so the agent opens both the same way.
#[derive(Clone)]
pub struct SqliteDesiredStateRepository {
    pool: SqlitePool,
    cipher: Arc<dyn SecretCipher>,
    clock: Arc<dyn Clock>,
}

impl fmt::Debug for SqliteDesiredStateRepository {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SqliteDesiredStateRepository")
            .field("pool", &self.pool)
            .finish_non_exhaustive()
    }
}

impl SqliteDesiredStateRepository {
    /// Wraps a pool opened with [`super::Schema::Agent`]. `cipher` holds the node
    /// key; `clock` stamps `updated_at`.
    #[must_use]
    pub fn new(pool: SqlitePool, cipher: Arc<dyn SecretCipher>, clock: Arc<dyn Clock>) -> Self {
        Self {
            pool,
            cipher,
            clock,
        }
    }

    fn seal(&self, desired: &DesiredService) -> Result<SealedService, RepositoryError> {
        let secrets = desired
            .secrets
            .iter()
            .map(|secret| {
                let sealed = self
                    .cipher
                    .seal(&secret.value, &secret.scope.associated_data(&secret.key))
                    .map_err(|e| RepositoryError::Backend(Box::new(e)))?;
                Ok((secret.scope, secret.key.clone(), sealed))
            })
            .collect::<Result<_, RepositoryError>>()?;
        Ok(SealedService {
            id: desired.id(),
            project_name: desired.spec.project.name.to_string(),
            service_name: desired.spec.service.name.to_string(),
            spec: spec_json(&desired.spec)?,
            revision: desired.spec.revision,
            secrets,
        })
    }
}

/// Reads one stored service and its secrets (inside the caller's transaction, so
/// the two reads are consistent).
async fn cached(
    conn: &mut SqliteConnection,
    row: &SqliteRow,
) -> Result<CachedService, RepositoryError> {
    let json: String = get(row, "spec")?;
    let spec = spec_from(&json, get(row, "revision")?)?;
    let rows = sqlx::query(
        "SELECT scope, key, id, key_id, nonce, ciphertext, updated_at FROM secrets_cache \
         WHERE service_id = ? ORDER BY scope, key",
    )
    .bind(spec.service.id.to_string())
    .fetch_all(&mut *conn)
    .await
    .map_err(map_err)?;
    let secrets = rows
        .iter()
        .map(|row| {
            let scope = match get::<String>(row, "scope")?.as_str() {
                "project" => SecretScope::Project(spec.project.id),
                "service" => SecretScope::Service(spec.service.id),
                other => return Err(corrupt("secrets_cache.scope", other)),
            };
            let updated_at = timestamp(row, "updated_at")?;
            Ok(Secret {
                id: parse::<SecretId>(row, "id")?,
                scope,
                key: parse(row, "key")?,
                sealed: SealedSecret {
                    key_id: get(row, "key_id")?,
                    nonce: get(row, "nonce")?,
                    ciphertext: get(row, "ciphertext")?,
                },
                created_at: updated_at,
                updated_at,
            })
        })
        .collect::<Result<_, RepositoryError>>()?;
    Ok(CachedService { spec, secrets })
}

#[async_trait]
impl DesiredStateRepository for SqliteDesiredStateRepository {
    async fn apply(&self, snapshot: &DesiredSnapshot) -> Result<(), RepositoryError> {
        // Every secret is checked to belong to its service: the `scope` column only
        // records whether it is the project's or the service's own.
        snapshot
            .validate()
            .map_err(|e| RepositoryError::Conflict(e.to_string()))?;
        // Seal before opening the transaction: no plaintext crosses into SQL.
        let services = snapshot
            .services
            .iter()
            .map(|service| self.seal(service))
            .collect::<Result<Vec<_>, _>>()?;
        let now = self.clock.now().as_millis();

        let mut tx = self.pool.begin().await.map_err(map_err)?;
        let stored: Vec<String> = sqlx::query_scalar("SELECT service_id FROM desired_services")
            .fetch_all(&mut *tx)
            .await
            .map_err(map_err)?;
        let stored = stored
            .iter()
            .map(|id| {
                id.parse::<ServiceId>()
                    .map_err(|e| corrupt("service_id", e))
            })
            .collect::<Result<Vec<_>, _>>()?;
        // Listed services are deleted and inserted again (their secrets cascade), so
        // renames within one snapshot never trip the unique name index.
        let doomed = snapshot
            .removals(stored)
            .into_iter()
            .chain(services.iter().map(|s| s.id));
        for id in doomed {
            sqlx::query("DELETE FROM desired_services WHERE service_id = ?")
                .bind(id.to_string())
                .execute(&mut *tx)
                .await
                .map_err(map_err)?;
        }
        for service in &services {
            sqlx::query(
                "INSERT INTO desired_services (service_id, project_name, service_name, spec, \
                 revision, updated_at) VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(service.id.to_string())
            .bind(&service.project_name)
            .bind(&service.service_name)
            .bind(&service.spec)
            .bind(service.revision)
            .bind(now)
            .execute(&mut *tx)
            .await
            .map_err(map_err)?;
            for (scope, key, sealed) in &service.secrets {
                sqlx::query(
                    "INSERT INTO secrets_cache (service_id, scope, key, id, key_id, nonce, \
                     ciphertext, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                )
                .bind(service.id.to_string())
                .bind(scope_column(*scope))
                .bind(key.as_str())
                .bind(SecretId::generate().to_string())
                .bind(&sealed.key_id)
                .bind(&sealed.nonce)
                .bind(&sealed.ciphertext)
                .bind(now)
                .execute(&mut *tx)
                .await
                .map_err(map_err)?;
            }
        }
        tx.commit().await.map_err(map_err)
    }

    async fn list(&self) -> Result<Vec<CachedService>, RepositoryError> {
        let mut tx = self.pool.begin().await.map_err(map_err)?;
        let rows = sqlx::query(
            "SELECT spec, revision FROM desired_services ORDER BY project_name, service_name",
        )
        .fetch_all(&mut *tx)
        .await
        .map_err(map_err)?;
        let mut services = Vec::with_capacity(rows.len());
        for row in &rows {
            services.push(cached(&mut tx, row).await?);
        }
        tx.commit().await.map_err(map_err)?;
        Ok(services)
    }

    async fn get(&self, service: ServiceId) -> Result<Option<CachedService>, RepositoryError> {
        let mut tx = self.pool.begin().await.map_err(map_err)?;
        let row = sqlx::query("SELECT spec, revision FROM desired_services WHERE service_id = ?")
            .bind(service.to_string())
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_err)?;
        let cached = match row {
            Some(row) => Some(cached(&mut tx, &row).await?),
            None => None,
        };
        tx.commit().await.map_err(map_err)?;
        Ok(cached)
    }

    async fn revisions(&self) -> Result<Vec<(ServiceId, i64)>, RepositoryError> {
        sqlx::query("SELECT service_id, revision FROM desired_services ORDER BY service_id")
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?
            .iter()
            .map(|row| Ok((parse(row, "service_id")?, get(row, "revision")?)))
            .collect()
    }

    async fn remove(&self, service: ServiceId) -> Result<bool, RepositoryError> {
        let result = sqlx::query("DELETE FROM desired_services WHERE service_id = ?")
            .bind(service.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected() > 0)
    }
}
