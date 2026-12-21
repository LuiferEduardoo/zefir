//! SQLite implementation of the agent's live-instance repository (`agent.db`).

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::ports::{InstanceRepository, RepositoryError};
use zefir_domain::{ServiceId, ServiceInstance};

use super::rows::{get, map_err, parse, timestamp};

/// [`InstanceRepository`] backed by the agent database.
#[derive(Debug, Clone)]
pub struct SqliteInstanceRepository {
    pool: SqlitePool,
}

impl SqliteInstanceRepository {
    /// Wraps a pool opened with [`super::Schema::Agent`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn instance_from_row(row: &SqliteRow) -> Result<ServiceInstance, RepositoryError> {
    Ok(ServiceInstance {
        service_id: parse(row, "service_id")?,
        container: get(row, "container")?,
        release_id: parse(row, "release_id")?,
        image: parse(row, "image")?,
        updated_at: timestamp(row, "updated_at")?,
    })
}

#[async_trait]
impl InstanceRepository for SqliteInstanceRepository {
    async fn get(&self, service: ServiceId) -> Result<Option<ServiceInstance>, RepositoryError> {
        sqlx::query(
            "SELECT service_id, container, release_id, image, updated_at \
             FROM service_instances WHERE service_id = ?",
        )
        .bind(service.to_string())
        .fetch_optional(&self.pool)
        .await
        .map_err(map_err)?
        .as_ref()
        .map(instance_from_row)
        .transpose()
    }

    async fn put(&self, instance: &ServiceInstance) -> Result<(), RepositoryError> {
        sqlx::query(
            "INSERT INTO service_instances (service_id, container, release_id, image, updated_at) \
             VALUES (?, ?, ?, ?, ?) ON CONFLICT (service_id) DO UPDATE SET \
             container = excluded.container, release_id = excluded.release_id, \
             image = excluded.image, updated_at = excluded.updated_at",
        )
        .bind(instance.service_id.to_string())
        .bind(&instance.container)
        .bind(instance.release_id.to_string())
        .bind(instance.image.as_str())
        .bind(instance.updated_at.as_millis())
        .execute(&self.pool)
        .await
        .map_err(map_err)?;
        Ok(())
    }

    async fn delete(&self, service: ServiceId) -> Result<(), RepositoryError> {
        sqlx::query("DELETE FROM service_instances WHERE service_id = ?")
            .bind(service.to_string())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(())
    }

    async fn list(&self) -> Result<Vec<ServiceInstance>, RepositoryError> {
        sqlx::query(
            "SELECT service_id, container, release_id, image, updated_at \
             FROM service_instances ORDER BY container",
        )
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?
        .iter()
        .map(instance_from_row)
        .collect()
    }
}
