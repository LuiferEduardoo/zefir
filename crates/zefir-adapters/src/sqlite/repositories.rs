//! SQLite implementations of the Control Plane repositories.

use std::collections::BTreeMap;
use std::num::NonZeroU16;

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use sqlx::{Sqlite, Transaction};
use zefir_domain::ports::{
    DomainRepository, ProjectRepository, RepositoryError, ServiceRepository,
};
use zefir_domain::{
    DeployStrategy, DesiredState, DisplayName, DomainId, EnvKey, EnvVars, Exposure, Hostname,
    ImageRef, ProbeKind, ProbeSpec, Project, ProjectId, ProjectName, RoutePath, SecretRef, Service,
    ServiceConnection, ServiceDomain, ServiceId, ServiceName, Tier,
};

use super::rows::{
    corrupt, duration, get, map_err, millis, not_found, parse, port, threshold, timestamp,
};
use super::volumes;

// ---------------------------------------------------------------------------
// Projects
// ---------------------------------------------------------------------------

/// [`ProjectRepository`] backed by the Control Plane database.
#[derive(Debug, Clone)]
pub struct SqliteProjectRepository {
    pool: SqlitePool,
}

impl SqliteProjectRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

macro_rules! select_projects {
    ($tail:literal) => {
        concat!(
            "SELECT id, name, display_name, internal_network, created_at FROM projects ",
            $tail
        )
    };
}

fn project_from_row(row: &SqliteRow) -> Result<Project, RepositoryError> {
    Ok(Project {
        id: parse(row, "id")?,
        name: parse(row, "name")?,
        display_name: get::<Option<String>>(row, "display_name")?
            .map(DisplayName::new)
            .transpose()
            .map_err(|e| corrupt("projects.display_name", e))?,
        internal_network: get(row, "internal_network")?,
        created_at: timestamp(row, "created_at")?,
    })
}

#[async_trait]
impl ProjectRepository for SqliteProjectRepository {
    async fn insert(&self, project: &Project) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO projects (id, name, display_name, internal_network, created_at) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(project.id.to_string())
        .bind(project.name.as_str())
        .bind(project.display_name.as_ref().map(DisplayName::as_str))
        .bind(project.internal_network)
        .bind(project.created_at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn update(&self, project: &Project) -> Result<(), RepositoryError> {
        let result = sqlx::query(
            "UPDATE projects SET name = ?, display_name = ?, internal_network = ? WHERE id = ?",
        )
        .bind(project.name.as_str())
        .bind(project.display_name.as_ref().map(DisplayName::as_str))
        .bind(project.internal_network)
        .bind(project.id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        if result.rows_affected() == 0 {
            return Err(not_found("project", &project.id));
        }
        Ok(())
    }

    async fn get(&self, id: ProjectId) -> Result<Option<Project>, RepositoryError> {
        sqlx::query(select_projects!("WHERE id = ?"))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(project_from_row)
            .transpose()
    }

    async fn find_by_name(&self, name: &ProjectName) -> Result<Option<Project>, RepositoryError> {
        sqlx::query(select_projects!("WHERE name = ?"))
            .bind(name.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(project_from_row)
            .transpose()
    }

    async fn list(&self) -> Result<Vec<Project>, RepositoryError> {
        sqlx::query(select_projects!("ORDER BY name"))
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?
            .iter()
            .map(project_from_row)
            .collect()
    }

    async fn delete(&self, id: ProjectId) -> Result<(), RepositoryError> {
        sqlx::query("DELETE FROM projects WHERE id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Services
// ---------------------------------------------------------------------------

/// [`ServiceRepository`] backed by the Control Plane database.
///
/// A service spans two tables: `services` and the optional `service_probes` row.
/// Plain environment variables and secret references are stored as JSON columns.
#[derive(Debug, Clone)]
pub struct SqliteServiceRepository {
    pool: SqlitePool,
}

impl SqliteServiceRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

macro_rules! select_services {
    ($tail:literal) => {
        concat!(
            "SELECT s.id, s.project_id, s.name, s.image, s.tier, s.public_port, s.env, ",
            "s.secret_keys, s.stop_grace_ms, s.desired_state, s.shed, s.created_at, ",
            "s.updated_at, s.migrate_cmd, s.command, s.connection, s.placement, s.volumes, s.deploy_strategy, p.kind AS probe_kind, p.http_path AS probe_path, ",
            "p.port AS probe_port, p.interval_ms AS probe_interval_ms, ",
            "p.timeout_ms AS probe_timeout_ms, p.healthy_threshold AS probe_healthy, ",
            "p.unhealthy_threshold AS probe_unhealthy ",
            "FROM services s LEFT JOIN service_probes p ON p.service_id = s.id ",
            $tail
        )
    };
}

fn encode_env(env: &EnvVars) -> Result<String, RepositoryError> {
    let map: BTreeMap<&str, &str> = env.iter().map(|(k, v)| (k.as_str(), v)).collect();
    serde_json::to_string(&map).map_err(|e| corrupt("env", e))
}

fn decode_env(raw: &str) -> Result<EnvVars, RepositoryError> {
    let map: BTreeMap<String, String> = serde_json::from_str(raw).map_err(|e| corrupt("env", e))?;
    map.into_iter()
        .map(|(k, v)| Ok((EnvKey::new(k).map_err(|e| corrupt("env", e))?, v)))
        .collect()
}

fn encode_secret_keys(secrets: &[SecretRef]) -> Result<String, RepositoryError> {
    let keys: Vec<&str> = secrets.iter().map(|s| s.key.as_str()).collect();
    serde_json::to_string(&keys).map_err(|e| corrupt("secret_keys", e))
}

fn decode_secret_keys(raw: &str) -> Result<Vec<SecretRef>, RepositoryError> {
    let keys: Vec<String> = serde_json::from_str(raw).map_err(|e| corrupt("secret_keys", e))?;
    keys.into_iter()
        .map(|k| {
            EnvKey::new(k)
                .map(|key| SecretRef { key })
                .map_err(|e| corrupt("secret_keys", e))
        })
        .collect()
}

fn encode_migrate_cmd(cmd: Option<&Vec<String>>) -> Result<Option<String>, RepositoryError> {
    cmd.map(|c| serde_json::to_string(c).map_err(|e| corrupt("migrate_cmd", e)))
        .transpose()
}

fn decode_migrate_cmd(raw: Option<String>) -> Result<Option<Vec<String>>, RepositoryError> {
    raw.map(|r| serde_json::from_str(&r).map_err(|e| corrupt("migrate_cmd", e)))
        .transpose()
}

/// The stored form of a [`ServiceConnection`].
#[derive(serde::Serialize, serde::Deserialize)]
struct ConnectionRow {
    scheme: String,
    username: Option<String>,
    port: u16,
    database: Option<String>,
    params: Option<String>,
    password_secret: Option<String>,
    url_secret: Option<String>,
}

fn encode_connection(c: Option<&ServiceConnection>) -> Result<Option<String>, RepositoryError> {
    c.map(|c| {
        serde_json::to_string(&ConnectionRow {
            scheme: c.scheme.clone(),
            username: c.username.clone(),
            port: c.port.get(),
            database: c.database.clone(),
            params: c.params.clone(),
            password_secret: c.password_secret.as_ref().map(|k| k.as_str().to_owned()),
            url_secret: c.url_secret.as_ref().map(|k| k.as_str().to_owned()),
        })
        .map_err(|e| corrupt("connection", e))
    })
    .transpose()
}

fn decode_connection(raw: Option<String>) -> Result<Option<ServiceConnection>, RepositoryError> {
    let Some(raw) = raw else { return Ok(None) };
    let row: ConnectionRow = serde_json::from_str(&raw).map_err(|e| corrupt("connection", e))?;
    let key = |k: Option<String>| {
        k.map(|k| EnvKey::new(k).map_err(|e| corrupt("connection", e)))
            .transpose()
    };
    Ok(Some(ServiceConnection {
        scheme: row.scheme,
        username: row.username,
        port: NonZeroU16::new(row.port).ok_or_else(|| corrupt("connection", "port 0"))?,
        database: row.database,
        params: row.params,
        password_secret: key(row.password_secret)?,
        url_secret: key(row.url_secret)?,
    }))
}

fn probe_from_row(row: &SqliteRow) -> Result<Option<ProbeSpec>, RepositoryError> {
    let Some(kind) = get::<Option<String>>(row, "probe_kind")? else {
        return Ok(None);
    };
    let kind = match kind.as_str() {
        "http" => ProbeKind::Http {
            path: get::<Option<String>>(row, "probe_path")?
                .ok_or_else(|| corrupt("probe_path", "missing for http probe"))?,
        },
        "tcp" => ProbeKind::Tcp,
        other => return Err(corrupt("probe_kind", other)),
    };
    Ok(Some(ProbeSpec {
        kind,
        port: port(row, "probe_port")?,
        interval: duration(row, "probe_interval_ms")?,
        timeout: duration(row, "probe_timeout_ms")?,
        healthy_threshold: threshold(row, "probe_healthy")?,
        unhealthy_threshold: threshold(row, "probe_unhealthy")?,
    }))
}

fn service_from_row(row: &SqliteRow) -> Result<Service, RepositoryError> {
    let exposure = match port(row, "public_port")? {
        Some(port) => Exposure::Public { port },
        None => Exposure::Internal,
    };
    Ok(Service {
        id: parse(row, "id")?,
        project_id: parse(row, "project_id")?,
        name: parse::<ServiceName>(row, "name")?,
        image: parse::<ImageRef>(row, "image")?,
        tier: parse::<Tier>(row, "tier")?,
        exposure,
        env: decode_env(&get::<String>(row, "env")?)?,
        secrets: decode_secret_keys(&get::<String>(row, "secret_keys")?)?,
        volumes: volumes::decode(&get::<String>(row, "volumes")?)?,
        deploy_strategy: parse::<DeployStrategy>(row, "deploy_strategy")?,
        probe: probe_from_row(row)?,
        migrate_cmd: decode_migrate_cmd(get(row, "migrate_cmd")?)?,
        command: decode_migrate_cmd(get(row, "command")?)?,
        connection: decode_connection(get(row, "connection")?)?,
        stop_grace: duration(row, "stop_grace_ms")?,
        desired_state: parse::<DesiredState>(row, "desired_state")?,
        shed: get(row, "shed")?,
        placement: get::<Option<String>>(row, "placement")?
            .map(|raw| raw.parse().map_err(|e| corrupt("placement", e)))
            .transpose()?,
        created_at: timestamp(row, "created_at")?,
        updated_at: timestamp(row, "updated_at")?,
    })
}

async fn write_probe(
    tx: &mut Transaction<'_, Sqlite>,
    service: &Service,
) -> Result<(), RepositoryError> {
    sqlx::query("DELETE FROM service_probes WHERE service_id = ?")
        .bind(service.id.to_string())
        .execute(&mut **tx)
        .await
        .map_err(map_err)?;
    let Some(probe) = &service.probe else {
        return Ok(());
    };
    let (kind, path) = match &probe.kind {
        ProbeKind::Http { path } => ("http", Some(path.as_str())),
        ProbeKind::Tcp => ("tcp", None),
    };
    sqlx::query(
        "INSERT INTO service_probes (service_id, kind, http_path, port, interval_ms, timeout_ms, \
         healthy_threshold, unhealthy_threshold) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(service.id.to_string())
    .bind(kind)
    .bind(path)
    .bind(probe.port.map(NonZeroU16::get))
    .bind(millis(probe.interval)?)
    .bind(millis(probe.timeout)?)
    .bind(probe.healthy_threshold.get())
    .bind(probe.unhealthy_threshold.get())
    .execute(&mut **tx)
    .await
    .map_err(map_err)?;
    Ok(())
}

#[async_trait]
impl ServiceRepository for SqliteServiceRepository {
    async fn insert(&self, service: &Service) -> Result<(), RepositoryError> {
        let mut tx = self.pool.begin().await.map_err(map_err)?;
        sqlx::query(
            "INSERT INTO services (id, project_id, name, image, tier, public_port, env, \
             secret_keys, stop_grace_ms, desired_state, shed, created_at, updated_at, \
             migrate_cmd, placement, volumes, deploy_strategy, command, connection) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(service.id.to_string())
        .bind(service.project_id.to_string())
        .bind(service.name.as_str())
        .bind(service.image.as_str())
        .bind(service.tier.as_str())
        .bind(service.exposure.port().map(NonZeroU16::get))
        .bind(encode_env(&service.env)?)
        .bind(encode_secret_keys(&service.secrets)?)
        .bind(millis(service.stop_grace)?)
        .bind(service.desired_state.as_str())
        .bind(service.shed)
        .bind(service.created_at.as_millis())
        .bind(service.updated_at.as_millis())
        .bind(encode_migrate_cmd(service.migrate_cmd.as_ref())?)
        .bind(service.placement.as_ref().map(ToString::to_string))
        .bind(volumes::encode(&service.volumes)?)
        .bind(service.deploy_strategy.as_str())
        .bind(encode_migrate_cmd(service.command.as_ref())?)
        .bind(encode_connection(service.connection.as_ref())?)
        .execute(&mut *tx)
        .await
        .map_err(map_err)?;
        write_probe(&mut tx, service).await?;
        tx.commit().await.map_err(map_err)
    }

    async fn update(&self, service: &Service) -> Result<(), RepositoryError> {
        let mut tx = self.pool.begin().await.map_err(map_err)?;
        let result = sqlx::query(
            "UPDATE services SET name = ?, image = ?, tier = ?, public_port = ?, env = ?, \
             secret_keys = ?, stop_grace_ms = ?, desired_state = ?, shed = ?, updated_at = ?, \
             migrate_cmd = ?, placement = ?, volumes = ?, deploy_strategy = ?, command = ?, connection = ? WHERE id = ? AND project_id = ?",
        )
        .bind(service.name.as_str())
        .bind(service.image.as_str())
        .bind(service.tier.as_str())
        .bind(service.exposure.port().map(NonZeroU16::get))
        .bind(encode_env(&service.env)?)
        .bind(encode_secret_keys(&service.secrets)?)
        .bind(millis(service.stop_grace)?)
        .bind(service.desired_state.as_str())
        .bind(service.shed)
        .bind(service.updated_at.as_millis())
        .bind(encode_migrate_cmd(service.migrate_cmd.as_ref())?)
        .bind(service.placement.as_ref().map(ToString::to_string))
        .bind(volumes::encode(&service.volumes)?)
        .bind(service.deploy_strategy.as_str())
        .bind(encode_migrate_cmd(service.command.as_ref())?)
        .bind(encode_connection(service.connection.as_ref())?)
        .bind(service.id.to_string())
        .bind(service.project_id.to_string())
        .execute(&mut *tx)
        .await
        .map_err(map_err)?;
        if result.rows_affected() == 0 {
            return Err(not_found("service", &service.id));
        }
        write_probe(&mut tx, service).await?;
        tx.commit().await.map_err(map_err)
    }

    async fn get(&self, id: ServiceId) -> Result<Option<Service>, RepositoryError> {
        sqlx::query(select_services!("WHERE s.id = ?"))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(service_from_row)
            .transpose()
    }

    async fn find_by_name(
        &self,
        project: ProjectId,
        name: &ServiceName,
    ) -> Result<Option<Service>, RepositoryError> {
        sqlx::query(select_services!("WHERE s.project_id = ? AND s.name = ?"))
            .bind(project.to_string())
            .bind(name.as_str())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(service_from_row)
            .transpose()
    }

    async fn list_by_project(&self, project: ProjectId) -> Result<Vec<Service>, RepositoryError> {
        sqlx::query(select_services!("WHERE s.project_id = ? ORDER BY s.name"))
            .bind(project.to_string())
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?
            .iter()
            .map(service_from_row)
            .collect()
    }

    async fn delete(&self, id: ServiceId) -> Result<(), RepositoryError> {
        sqlx::query("DELETE FROM services WHERE id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Domains
// ---------------------------------------------------------------------------

/// [`DomainRepository`] backed by the Control Plane database.
#[derive(Debug, Clone)]
pub struct SqliteDomainRepository {
    pool: SqlitePool,
}

impl SqliteDomainRepository {
    /// Wraps a pool opened with [`super::Schema::Control`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

macro_rules! select_domains {
    ($tail:literal) => {
        concat!(
            "SELECT id, service_id, hostname, path, created_at FROM service_domains ",
            $tail
        )
    };
}

fn domain_from_row(row: &SqliteRow) -> Result<ServiceDomain, RepositoryError> {
    let path = match get::<String>(row, "path")?.as_str() {
        "" => None,
        _ => Some(parse(row, "path")?),
    };
    Ok(ServiceDomain {
        id: parse::<DomainId>(row, "id")?,
        service_id: parse(row, "service_id")?,
        hostname: parse::<Hostname>(row, "hostname")?,
        path,
        created_at: timestamp(row, "created_at")?,
    })
}

#[async_trait]
impl DomainRepository for SqliteDomainRepository {
    async fn insert(&self, domain: &ServiceDomain) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO service_domains (id, service_id, hostname, path, created_at) \
             VALUES (?, ?, ?, ?, ?)",
        )
        .bind(domain.id.to_string())
        .bind(domain.service_id.to_string())
        .bind(domain.hostname.as_str())
        .bind(domain.path.as_ref().map_or("", RoutePath::as_str))
        .bind(domain.created_at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn list_by_service(
        &self,
        service: ServiceId,
    ) -> Result<Vec<ServiceDomain>, RepositoryError> {
        sqlx::query(select_domains!(
            "WHERE service_id = ? ORDER BY hostname, path"
        ))
        .bind(service.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(domain_from_row)
        .collect()
    }

    async fn list_by_hostname(
        &self,
        hostname: &Hostname,
    ) -> Result<Vec<ServiceDomain>, RepositoryError> {
        sqlx::query(select_domains!("WHERE hostname = ? ORDER BY path"))
            .bind(hostname.as_str())
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?
            .iter()
            .map(domain_from_row)
            .collect()
    }

    async fn delete(&self, id: DomainId) -> Result<(), RepositoryError> {
        sqlx::query("DELETE FROM service_domains WHERE id = ?")
            .bind(id.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(())
    }
}
