//! SQLite repository for 1-minute metric rollups (agent database).

use async_trait::async_trait;
use sqlx::sqlite::{SqlitePool, SqliteRow};
use zefir_domain::Timestamp;
use zefir_domain::monitor::{Aggregate, MetricSubject, Rollup};
use zefir_domain::ports::{MetricRollupRepository, RepositoryError};

use super::rows::{corrupt, get, map_err, parse, timestamp};

/// [`MetricRollupRepository`] backed by the agent database.
#[derive(Debug, Clone)]
pub struct SqliteMetricRollupRepository {
    pool: SqlitePool,
}

impl SqliteMetricRollupRepository {
    /// Wraps a pool opened with [`super::Schema::Agent`].
    #[must_use]
    pub fn new(pool: SqlitePool) -> Self {
        Self { pool }
    }
}

fn rollup_from_row(row: &SqliteRow) -> Result<Rollup, RepositoryError> {
    let samples: i64 = get(row, "samples")?;
    Ok(Rollup {
        subject: parse::<MetricSubject>(row, "subject")?,
        metric: get(row, "metric")?,
        bucket_start: timestamp(row, "bucket_start")?,
        value: Aggregate {
            min: get(row, "min")?,
            max: get(row, "max")?,
            avg: get(row, "avg")?,
            samples: u32::try_from(samples).map_err(|e| corrupt("samples", e))?,
        },
    })
}

#[async_trait]
impl MetricRollupRepository for SqliteMetricRollupRepository {
    async fn upsert(&self, rollups: &[Rollup]) -> Result<(), RepositoryError> {
        let mut tx = self.pool.begin().await.map_err(map_err)?;
        for r in rollups {
            sqlx::query(
                "INSERT INTO metric_rollups (subject, metric, bucket_start, min, max, avg, \
                 samples) VALUES (?, ?, ?, ?, ?, ?, ?) \
                 ON CONFLICT (subject, metric, bucket_start) DO UPDATE SET min = excluded.min, \
                 max = excluded.max, avg = excluded.avg, samples = excluded.samples",
            )
            .bind(r.subject.to_string())
            .bind(&r.metric)
            .bind(r.bucket_start.as_millis())
            .bind(r.value.min)
            .bind(r.value.max)
            .bind(r.value.avg)
            .bind(i64::from(r.value.samples.max(1)))
            .execute(&mut *tx)
            .await
            .map_err(map_err)?;
        }
        tx.commit().await.map_err(map_err)
    }

    async fn range(
        &self,
        subject: MetricSubject,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<Rollup>, RepositoryError> {
        let rows = sqlx::query(
            "SELECT * FROM metric_rollups WHERE subject = ? AND bucket_start BETWEEN ? AND ? \
             ORDER BY bucket_start, metric",
        )
        .bind(subject.to_string())
        .bind(from.as_millis())
        .bind(to.as_millis())
        .fetch_all(&self.pool)
        .await
        .map_err(map_err)?;
        rows.iter().map(rollup_from_row).collect()
    }

    async fn delete_before(&self, before: Timestamp) -> Result<u64, RepositoryError> {
        let result = sqlx::query("DELETE FROM metric_rollups WHERE bucket_start < ?")
            .bind(before.as_millis())
            .execute(&self.pool)
            .await
            .map_err(map_err)?;
        Ok(result.rows_affected())
    }
}
