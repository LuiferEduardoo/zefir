//! Monitoring use cases: metrics, health, and access to the alerting hub.

use std::sync::Arc;
use std::time::Duration;

use zefir_agent::monitor::ServiceHealth;
use zefir_domain::monitor::{MetricSeries, MetricSubject, MetricsQuery, Resolution};
use zefir_domain::{Timestamp, ValidationError};

use super::{AppError, ControlPlane};
use crate::monitoring::MonitoringHub;

/// Default metrics range: the last 15 minutes.
const DEFAULT_RANGE: Duration = Duration::from_mins(15);
/// Longest metrics range: 31 days.
const MAX_RANGE: Duration = Duration::from_hours(31 * 24);

/// A requested time range and resolution (all optional).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RangeInput {
    /// Start, Unix milliseconds; default `to - 15 min`.
    pub from: Option<i64>,
    /// End, Unix milliseconds; default now.
    pub to: Option<i64>,
    /// `raw` or `1m`; default by range.
    pub resolution: Option<Resolution>,
}

impl ControlPlane {
    /// The alerting hub.
    ///
    /// # Errors
    ///
    /// `Unavailable` when monitoring is not enabled.
    pub fn monitoring(&self) -> Result<&Arc<MonitoringHub>, AppError> {
        self.hub()
    }

    fn query(&self, subject: MetricSubject, range: RangeInput) -> Result<MetricsQuery, AppError> {
        let to = range
            .to
            .map_or_else(|| self.clock.now(), Timestamp::from_millis);
        let from = range.from.map_or_else(
            || {
                Timestamp::from_millis(
                    to.as_millis()
                        .saturating_sub(i64::try_from(DEFAULT_RANGE.as_millis()).unwrap_or(0)),
                )
            },
            Timestamp::from_millis,
        );
        if from > to || to.duration_since(from) > MAX_RANGE {
            return Err(ValidationError::new(
                "metrics range",
                format!("from={} to={}", from.as_millis(), to.as_millis()),
                "from must precede to, and the range is at most 31 days",
            )
            .into());
        }
        Ok(MetricsQuery {
            subject,
            from,
            to,
            resolution: range.resolution,
        })
    }

    /// Host metrics of the node.
    ///
    /// # Errors
    ///
    /// `Invalid` range, `Unavailable` without an agent or monitoring.
    pub async fn host_metrics(&self, range: RangeInput) -> Result<MetricSeries, AppError> {
        let query = self.query(MetricSubject::Host, range)?;
        Ok(self.agent()?.metrics(query).await?)
    }

    /// Metrics of a service's live container, from the first node it is placed
    /// on.
    ///
    /// # Errors
    ///
    /// `NotFound` service, `Invalid` range, `Unavailable`.
    pub async fn service_metrics(
        &self,
        project: &str,
        service: &str,
        range: RangeInput,
    ) -> Result<MetricSeries, AppError> {
        let (_, service) = self.find_service(project, service).await?;
        let query = self.query(MetricSubject::Service(service.id), range)?;
        let node = self.primary_node(&service).await?;
        Ok(node.agent.metrics(query).await?)
    }

    /// The health of every monitored service.
    ///
    /// # Errors
    ///
    /// `Unavailable` without an agent or monitoring.
    pub async fn health(&self) -> Result<Vec<ServiceHealth>, AppError> {
        Ok(self.agent()?.health().await?)
    }

    /// The health of one service; `None` if it is not monitored (stopped, shed,
    /// never deployed, being deployed, or internal without a probe).
    ///
    /// # Errors
    ///
    /// `NotFound` service, `Unavailable`.
    pub async fn service_health(
        &self,
        project: &str,
        service: &str,
    ) -> Result<Option<ServiceHealth>, AppError> {
        let (_, service) = self.find_service(project, service).await?;
        let node = self.primary_node(&service).await?;
        Ok(node
            .agent
            .health()
            .await?
            .into_iter()
            .find(|h| h.service.id == service.id))
    }
}
