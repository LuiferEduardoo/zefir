//! SQLite implementations of the release and deployment repositories (`cp.db`, and
//! the mirrored tables of `agent.db` on a remote node).

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::ports::{DeploymentRepository, ReleaseRepository, RepositoryError};
use zefir_domain::{
    DeployTrigger, Deployment, DeploymentEvent, DeploymentId, DeploymentStatus, ImageRef, Release,
    ReleaseId, RolloutId, ServiceId, Timestamp,
};

use super::rows::{corrupt, get, map_err, not_found, parse, timestamp};

fn limit(value: usize) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn optional_image(row: &SqliteRow, column: &str) -> Result<Option<ImageRef>, RepositoryError> {
    get::<Option<String>>(row, column)?
        .map(|raw| ImageRef::new(raw).map_err(|e| corrupt(column, e)))
        .transpose()
}

// ---------------------------------------------------------------------------
// Releases
// ---------------------------------------------------------------------------

/// [`ReleaseRepository`] backed by the Control Plane or agent database.
#[derive(Debug, Clone)]
pub struct SqliteReleaseRepository {
    pool: SqlitePool,
}

impl SqliteReleaseRepository {
    /// Wraps a pool opened with [`super::Schema::Control`] or, on a remote node,
    /// [`super::Schema::Agent`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

macro_rules! select_releases {
    ($tail:literal) => {
        concat!(
            "SELECT id, service_id, image, digest, created_at, deployed_at FROM releases ",
            $tail
        )
    };
}

fn release_from_row(row: &SqliteRow) -> Result<Release, RepositoryError> {
    Ok(Release {
        id: parse(row, "id")?,
        service_id: parse(row, "service_id")?,
        image: parse(row, "image")?,
        digest: optional_image(row, "digest")?,
        created_at: timestamp(row, "created_at")?,
        deployed_at: get::<Option<i64>>(row, "deployed_at")?.map(Timestamp::from_millis),
    })
}

fn images(rows: &[SqliteRow]) -> Result<Vec<ImageRef>, RepositoryError> {
    let mut images = Vec::new();
    for row in rows {
        images.push(parse(row, "image")?);
        images.extend(optional_image(row, "digest")?);
    }
    images.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    images.dedup();
    Ok(images)
}

#[async_trait]
impl ReleaseRepository for SqliteReleaseRepository {
    async fn insert(&self, release: &Release) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO releases (id, service_id, image, digest, created_at, deployed_at) \
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(release.id.to_string())
        .bind(release.service_id.to_string())
        .bind(release.image.as_str())
        .bind(release.digest.as_ref().map(ImageRef::as_str))
        .bind(release.created_at.as_millis())
        .bind(release.deployed_at.map(Timestamp::as_millis))
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn get(&self, id: ReleaseId) -> Result<Option<Release>, RepositoryError> {
        sqlx::query(select_releases!("WHERE id = ?"))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(release_from_row)
            .transpose()
    }

    async fn mark_deployed(
        &self,
        id: ReleaseId,
        digest: Option<ImageRef>,
        at: Timestamp,
    ) -> Result<(), RepositoryError> {
        let result = sqlx::query(
            "UPDATE releases SET deployed_at = ?, digest = coalesce(?, digest) WHERE id = ?",
        )
        .bind(at.as_millis())
        .bind(digest.as_ref().map(ImageRef::as_str))
        .bind(id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        if result.rows_affected() == 0 {
            return Err(not_found("release", &id));
        }
        Ok(())
    }

    async fn list_deployed(
        &self,
        service: ServiceId,
        count: usize,
    ) -> Result<Vec<Release>, RepositoryError> {
        sqlx::query(select_releases!(
            "WHERE service_id = ? AND deployed_at IS NOT NULL \
             ORDER BY deployed_at DESC, id DESC LIMIT ?"
        ))
        .bind(service.to_string())
        .bind(limit(count))
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(release_from_row)
        .collect()
    }

    async fn images_of_service(
        &self,
        service: ServiceId,
    ) -> Result<Vec<ImageRef>, RepositoryError> {
        let rows = sqlx::query("SELECT image, digest FROM releases WHERE service_id = ?")
            .bind(service.to_string())
            .fetch_all(&self.pool)
            .await
            .map_err(map_err)?;
        images(&rows)
    }

    async fn retained_images(&self, keep: usize) -> Result<Vec<ImageRef>, RepositoryError> {
        let rows = sqlx::query(
            "SELECT image, digest FROM (SELECT image, digest, row_number() OVER \
             (PARTITION BY service_id ORDER BY deployed_at DESC, id DESC) AS rank \
             FROM releases WHERE deployed_at IS NOT NULL) WHERE rank <= ?",
        )
        .bind(limit(keep))
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?;
        images(&rows)
    }
}

// ---------------------------------------------------------------------------
// Deployments
// ---------------------------------------------------------------------------

/// [`DeploymentRepository`] backed by the Control Plane or agent database.
///
/// The deploy lock is a partial unique index: `deployments_one_active_per_service_node`
/// in `cp.db` (one active deployment per service and node),
/// `deployments_one_active_per_service` in `agent.db`.
#[derive(Debug, Clone)]
pub struct SqliteDeploymentRepository {
    pool: SqlitePool,
}

impl SqliteDeploymentRepository {
    /// Wraps a pool opened with [`super::Schema::Control`] or, on a remote node,
    /// [`super::Schema::Agent`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

macro_rules! select_deployments {
    ($tail:literal) => {
        concat!(
            "SELECT id, service_id, release_id, node_id, rollout_id, status, triggered_by, ",
            "started_at, finished_at, error FROM deployments ",
            $tail
        )
    };
}

fn deployment_from_row(row: &SqliteRow) -> Result<Deployment, RepositoryError> {
    Ok(Deployment {
        id: parse(row, "id")?,
        service_id: parse(row, "service_id")?,
        release_id: parse(row, "release_id")?,
        node_id: get::<Option<String>>(row, "node_id")?
            .map(|raw| raw.parse().map_err(|e| corrupt("node_id", e)))
            .transpose()?,
        rollout_id: get::<Option<String>>(row, "rollout_id")?
            .map(|raw| raw.parse().map_err(|e| corrupt("rollout_id", e)))
            .transpose()?,
        status: parse::<DeploymentStatus>(row, "status")?,
        trigger: parse::<DeployTrigger>(row, "triggered_by")?,
        started_at: timestamp(row, "started_at")?,
        finished_at: get::<Option<i64>>(row, "finished_at")?.map(Timestamp::from_millis),
        error: get(row, "error")?,
    })
}

async fn insert_deployment<'e>(
    executor: impl sqlx::SqliteExecutor<'e>,
    deployment: &Deployment,
) -> Result<(), RepositoryError> {
    sqlx::query(
        "INSERT INTO deployments (id, service_id, release_id, node_id, rollout_id, status, \
         triggered_by, started_at, finished_at, error) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(deployment.id.to_string())
    .bind(deployment.service_id.to_string())
    .bind(deployment.release_id.to_string())
    .bind(deployment.node_id.map(|id| id.to_string()))
    .bind(deployment.rollout_id.map(|id| id.to_string()))
    .bind(deployment.status.as_str())
    .bind(deployment.trigger.as_str())
    .bind(deployment.started_at.as_millis())
    .bind(deployment.finished_at.map(Timestamp::as_millis))
    .bind(deployment.error.as_deref())
    .execute(executor)
    .await
    .map_err(map_err)?;
    Ok(())
}

#[async_trait]
impl DeploymentRepository for SqliteDeploymentRepository {
    async fn insert(&self, deployment: &Deployment) -> Result<(), RepositoryError> {
        insert_deployment(&self.pool, deployment).await
    }

    async fn insert_all(&self, deployments: &[Deployment]) -> Result<(), RepositoryError> {
        let mut tx = self.pool.begin().await.map_err(map_err)?;
        for deployment in deployments {
            insert_deployment(&mut *tx, deployment).await?;
        }
        tx.commit().await.map_err(map_err)
    }

    async fn update(&self, deployment: &Deployment) -> Result<(), RepositoryError> {
        let result = sqlx::query(
            "UPDATE deployments SET status = ?, finished_at = ?, error = ? WHERE id = ?",
        )
        .bind(deployment.status.as_str())
        .bind(deployment.finished_at.map(Timestamp::as_millis))
        .bind(deployment.error.as_deref())
        .bind(deployment.id.to_string())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        if result.rows_affected() == 0 {
            return Err(not_found("deployment", &deployment.id));
        }
        Ok(())
    }

    async fn get(&self, id: DeploymentId) -> Result<Option<Deployment>, RepositoryError> {
        sqlx::query(select_deployments!("WHERE id = ?"))
            .bind(id.to_string())
            .fetch_optional(&self.pool)
            .await
            .map_err(map_err)?
            .as_ref()
            .map(deployment_from_row)
            .transpose()
    }

    async fn list_by_service(
        &self,
        service: ServiceId,
        count: usize,
    ) -> Result<Vec<Deployment>, RepositoryError> {
        sqlx::query(select_deployments!(
            "WHERE service_id = ? ORDER BY started_at DESC, id DESC LIMIT ?"
        ))
        .bind(service.to_string())
        .bind(limit(count))
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(deployment_from_row)
        .collect()
    }

    async fn list_recent(&self, count: usize) -> Result<Vec<Deployment>, RepositoryError> {
        sqlx::query(select_deployments!(
            "ORDER BY started_at DESC, id DESC LIMIT ?"
        ))
        .bind(limit(count))
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(deployment_from_row)
        .collect()
    }

    async fn list_by_rollout(
        &self,
        rollout: RolloutId,
    ) -> Result<Vec<Deployment>, RepositoryError> {
        sqlx::query(select_deployments!(
            "WHERE rollout_id = ? ORDER BY started_at, id"
        ))
        .bind(rollout.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(deployment_from_row)
        .collect()
    }

    async fn list_active(&self) -> Result<Vec<Deployment>, RepositoryError> {
        sqlx::query(select_deployments!(
            "WHERE status NOT IN ('succeeded', 'failed') ORDER BY started_at, id"
        ))
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(deployment_from_row)
        .collect()
    }

    /// The unique index `deployment_events_once` of `cp.db` makes the insert
    /// idempotent there; `agent.db` (one writer per deployment) has no such
    /// index and always records the event.
    async fn append_event(&self, event: &DeploymentEvent) -> Result<bool, RepositoryError> {
        let result = sqlx::query(
            "INSERT INTO deployment_events (deployment_id, status, message, output, at) \
             VALUES (?, ?, ?, ?, ?) ON CONFLICT DO NOTHING",
        )
        .bind(event.deployment_id.to_string())
        .bind(event.status.as_str())
        .bind(&event.message)
        .bind(event.output.as_deref())
        .bind(event.at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(result.rows_affected() == 1)
    }

    async fn events(&self, id: DeploymentId) -> Result<Vec<DeploymentEvent>, RepositoryError> {
        sqlx::query(
            "SELECT deployment_id, status, message, output, at FROM deployment_events \
             WHERE deployment_id = ? ORDER BY id",
        )
        .bind(id.to_string())
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(|row| {
            Ok(DeploymentEvent {
                deployment_id: parse(row, "deployment_id")?,
                status: parse(row, "status")?,
                message: get(row, "message")?,
                output: get(row, "output")?,
                at: timestamp(row, "at")?,
            })
        })
        .collect()
    }
}
