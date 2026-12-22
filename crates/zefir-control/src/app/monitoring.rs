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

    /// Host metrics of `node`, or of the default node.
    ///
    /// # Errors
    ///
    /// `Invalid` range, the errors of choosing the node (`400` "specify a
    /// node" with several remote nodes and no local one, `404`, `409`
    /// revoked), `Unavailable` when the node is offline or runs no monitor.
    pub async fn host_metrics(
        &self,
        node: Option<&str>,
        range: RangeInput,
    ) -> Result<MetricSeries, AppError> {
        let query = self.query(MetricSubject::Host, range)?;
        let node = self.node_target(node).await?;
        Ok(node.agent.metrics(query).await?)
    }

    /// Metrics of a service's live container on `node`, or on the only node
    /// it is placed on.
    ///
    /// # Errors
    ///
    /// `NotFound` service, `Invalid` range, `BadRequest` ("specify a node")
    /// for a service on several nodes without `node`, `Conflict` when `node`
    /// does not run it, `Unavailable`.
    pub async fn service_metrics(
        &self,
        project: &str,
        service: &str,
        node: Option<&str>,
        range: RangeInput,
    ) -> Result<MetricSeries, AppError> {
        let (_, service) = self.find_service(project, service).await?;
        let query = self.query(MetricSubject::Service(service.id), range)?;
        let node = self.service_node(&service, node).await?;
        Ok(node.agent.metrics(query).await?)
    }

    /// The health of every service monitored by `node`, or by the default
    /// node.
    ///
    /// # Errors
    ///
    /// Like [`Self::host_metrics`].
    pub async fn health(&self, node: Option<&str>) -> Result<Vec<ServiceHealth>, AppError> {
        Ok(self.node_target(node).await?.agent.health().await?)
    }

    /// The health of one service on `node`, or on the only node it is placed
    /// on; `None` if that node does not monitor it (stopped, shed, never
    /// deployed, being deployed, or internal without a probe).
    ///
    /// # Errors
    ///
    /// Like [`Self::service_metrics`].
    pub async fn service_health(
        &self,
        project: &str,
        service: &str,
        node: Option<&str>,
    ) -> Result<Option<ServiceHealth>, AppError> {
        let (_, service) = self.find_service(project, service).await?;
        let node = self.service_node(&service, node).await?;
        Ok(node
            .agent
            .health()
            .await?
            .into_iter()
            .find(|h| h.service.id == service.id))
    }
}
