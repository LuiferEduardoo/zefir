//! Monitoring: events, metrics and health.

use std::time::Duration;

use zefir_domain::monitor::{
    Aggregate, HealthState, HealthTransition, MetricSeries, MetricSubject, MetricsQuery,
    MonitorEvent, Resolution, Sample, SeriesPoint, ServiceRef,
};
use zefir_domain::{NodeName, Timestamp};
use zefir_proto::v1 as pb;

use super::{FromProto, IntoProto, WireError, at, decode_all, encode_all, enum_mapping, millis};
use super::{parse, required};
use crate::monitor::{MetricsSnapshot, ServiceHealth};

enum_mapping! {
    /// [`HealthState`].
    decode_health_state, encode_health_state, pb::HealthState => HealthState {
        Unknown <=> HealthState::Unknown,
        Healthy <=> HealthState::Healthy,
        Unhealthy <=> HealthState::Unhealthy,
    }
}

enum_mapping! {
    /// [`Resolution`].
    decode_resolution, encode_resolution, pb::Resolution => Resolution {
        Raw <=> Resolution::Raw,
        Minute <=> Resolution::Minute,
    }
}

impl FromProto<pb::ServiceRef> for ServiceRef {
    fn from_proto(proto: pb::ServiceRef) -> Result<Self, WireError> {
        Ok(Self {
            id: parse("service_ref.id", &proto.id)?,
            project: parse("service_ref.project", &proto.project)?,
            name: parse("service_ref.name", &proto.name)?,
        })
    }
}

impl IntoProto<pb::ServiceRef> for ServiceRef {
    fn into_proto(self) -> pb::ServiceRef {
        pb::ServiceRef {
            id: self.id.to_string(),
            project: self.project.to_string(),
            name: self.name.to_string(),
        }
    }
}

/// Decodes a required [`ServiceRef`] field.
fn service(field: &'static str, proto: Option<pb::ServiceRef>) -> Result<ServiceRef, WireError> {
    ServiceRef::from_proto(required(field, proto)?)
}

impl FromProto<pb::HealthTransition> for HealthTransition {
    fn from_proto(proto: pb::HealthTransition) -> Result<Self, WireError> {
        Ok(Self {
            from: decode_health_state("transition.from", proto.from)?,
            to: decode_health_state("transition.to", proto.to)?,
            at: at(proto.at),
            reason: proto.reason,
        })
    }
}

impl IntoProto<pb::HealthTransition> for HealthTransition {
    fn into_proto(self) -> pb::HealthTransition {
        pb::HealthTransition {
            from: encode_health_state(self.from),
            to: encode_health_state(self.to),
            at: self.at.as_millis(),
            reason: self.reason,
        }
    }
}

impl FromProto<pb::MonitorEvent> for MonitorEvent {
    fn from_proto(proto: pb::MonitorEvent) -> Result<Self, WireError> {
        use pb::monitor_event::Kind;
        Ok(match required("event.kind", proto.kind)? {
            Kind::HealthChanged(e) => Self::HealthChanged {
                service: service("health_changed.service", e.service)?,
                transition: HealthTransition::from_proto(required(
                    "health_changed.transition",
                    e.transition,
                )?)?,
            },
            Kind::CrashLoopStarted(e) => Self::CrashLoopStarted {
                service: service("crash_loop_started.service", e.service)?,
                crashes: e.crashes,
                window: Duration::from_millis(e.window_ms),
                at: at(e.at),
            },
            Kind::CrashLoopRecovered(e) => Self::CrashLoopRecovered {
                service: service("crash_loop_recovered.service", e.service)?,
                at: at(e.at),
            },
            Kind::DiskUsage(e) => Self::DiskUsage {
                mount: e.mount,
                used_percent: e.used_percent,
                threshold: e.threshold,
                raised: e.raised,
                at: at(e.at),
            },
            Kind::AutoRestarted(e) => Self::AutoRestarted {
                service: service("auto_restarted.service", e.service)?,
                attempt: e.attempt,
                error: e.error,
                at: at(e.at),
            },
            Kind::Shedding(e) => Self::Shedding {
                active: e.active,
                services: decode_all(e.services)?,
                at: at(e.at),
            },
        })
    }
}

impl IntoProto<pb::MonitorEvent> for MonitorEvent {
    fn into_proto(self) -> pb::MonitorEvent {
        use pb::monitor_event::{self as e, Kind};
        let kind = match self {
            Self::HealthChanged {
                service,
                transition,
            } => Kind::HealthChanged(e::HealthChanged {
                service: Some(service.into_proto()),
                transition: Some(transition.into_proto()),
            }),
            Self::CrashLoopStarted {
                service,
                crashes,
                window,
                at,
            } => Kind::CrashLoopStarted(e::CrashLoopStarted {
                service: Some(service.into_proto()),
                crashes,
                window_ms: millis(window),
                at: at.as_millis(),
            }),
            Self::CrashLoopRecovered { service, at } => {
                Kind::CrashLoopRecovered(e::CrashLoopRecovered {
                    service: Some(service.into_proto()),
                    at: at.as_millis(),
                })
            }
            Self::DiskUsage {
                mount,
                used_percent,
                threshold,
                raised,
                at,
            } => Kind::DiskUsage(e::DiskUsage {
                mount,
                used_percent,
                threshold,
                raised,
                at: at.as_millis(),
            }),
            Self::AutoRestarted {
                service,
                attempt,
                error,
                at,
            } => Kind::AutoRestarted(e::AutoRestarted {
                service: Some(service.into_proto()),
                attempt,
                error,
                at: at.as_millis(),
            }),
            Self::Shedding {
                active,
                services,
                at,
            } => Kind::Shedding(e::Shedding {
                active,
                services: encode_all(services),
                at: at.as_millis(),
            }),
        };
        pb::MonitorEvent { kind: Some(kind) }
    }
}

impl FromProto<pb::Sample> for Sample {
    fn from_proto(proto: pb::Sample) -> Result<Self, WireError> {
        Ok(Self {
            at: at(proto.at),
            values: proto.values,
        })
    }
}

impl IntoProto<pb::Sample> for Sample {
    fn into_proto(self) -> pb::Sample {
        pb::Sample {
            at: self.at.as_millis(),
            values: self.values,
        }
    }
}

/// The latest metrics of a node as they travel on the wire (`Metrics`): a
/// [`MetricsSnapshot`] without the node name, which the Control Plane takes from
/// the session's peer certificate.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeMetrics {
    /// When it was taken.
    pub at: Timestamp,
    /// Host metrics, if they could be read.
    pub host: Option<Sample>,
    /// Metrics of each running service.
    pub services: Vec<(ServiceRef, Sample)>,
}

impl NodeMetrics {
    /// The snapshot of `node`.
    #[must_use]
    pub fn into_snapshot(self, node: NodeName) -> MetricsSnapshot {
        MetricsSnapshot {
            node,
            at: self.at,
            host: self.host,
            services: self.services,
        }
    }
}

impl From<MetricsSnapshot> for NodeMetrics {
    /// Drops the node name.
    fn from(snapshot: MetricsSnapshot) -> Self {
        Self {
            at: snapshot.at,
            host: snapshot.host,
            services: snapshot.services,
        }
    }
}

impl FromProto<pb::Metrics> for NodeMetrics {
    fn from_proto(proto: pb::Metrics) -> Result<Self, WireError> {
        let services = proto
            .services
            .into_iter()
            .map(|s| {
                Ok((
                    service("service_sample.service", s.service)?,
                    Sample::from_proto(required("service_sample.sample", s.sample)?)?,
                ))
            })
            .collect::<Result<_, WireError>>()?;
        Ok(Self {
            at: at(proto.at),
            host: proto.host.map(Sample::from_proto).transpose()?,
            services,
        })
    }
}

impl IntoProto<pb::Metrics> for NodeMetrics {
    fn into_proto(self) -> pb::Metrics {
        pb::Metrics {
            at: self.at.as_millis(),
            host: self.host.map(IntoProto::into_proto),
            services: self
                .services
                .into_iter()
                .map(|(service, sample)| pb::ServiceSample {
                    service: Some(service.into_proto()),
                    sample: Some(sample.into_proto()),
                })
                .collect(),
        }
    }
}

impl FromProto<pb::MetricSubject> for MetricSubject {
    fn from_proto(proto: pb::MetricSubject) -> Result<Self, WireError> {
        Ok(match required("subject.kind", proto.kind)? {
            pb::metric_subject::Kind::Host(pb::Empty {}) => Self::Host,
            pb::metric_subject::Kind::ServiceId(id) => {
                Self::Service(parse("subject.service_id", &id)?)
            }
        })
    }
}

impl IntoProto<pb::MetricSubject> for MetricSubject {
    fn into_proto(self) -> pb::MetricSubject {
        let kind = match self {
            Self::Host => pb::metric_subject::Kind::Host(pb::Empty {}),
            Self::Service(id) => pb::metric_subject::Kind::ServiceId(id.to_string()),
        };
        pb::MetricSubject { kind: Some(kind) }
    }
}

impl FromProto<pb::MetricsQuery> for MetricsQuery {
    fn from_proto(proto: pb::MetricsQuery) -> Result<Self, WireError> {
        Ok(Self {
            subject: MetricSubject::from_proto(required("query.subject", proto.subject)?)?,
            from: at(proto.from),
            to: at(proto.to),
            resolution: proto
                .resolution
                .map(|r| decode_resolution("query.resolution", r))
                .transpose()?,
        })
    }
}

impl IntoProto<pb::MetricsQuery> for MetricsQuery {
    fn into_proto(self) -> pb::MetricsQuery {
        pb::MetricsQuery {
            subject: Some(self.subject.into_proto()),
            from: self.from.as_millis(),
            to: self.to.as_millis(),
            resolution: self.resolution.map(encode_resolution),
        }
    }
}

impl FromProto<pb::Aggregate> for Aggregate {
    fn from_proto(proto: pb::Aggregate) -> Result<Self, WireError> {
        Ok(Self {
            min: proto.min,
            max: proto.max,
            avg: proto.avg,
            samples: proto.samples,
        })
    }
}

impl IntoProto<pb::Aggregate> for Aggregate {
    fn into_proto(self) -> pb::Aggregate {
        pb::Aggregate {
            min: self.min,
            max: self.max,
            avg: self.avg,
            samples: self.samples,
        }
    }
}

impl FromProto<pb::MetricSeries> for MetricSeries {
    fn from_proto(proto: pb::MetricSeries) -> Result<Self, WireError> {
        let points = proto
            .points
            .into_iter()
            .map(|point| {
                let values = point
                    .values
                    .into_iter()
                    .map(|(name, value)| Ok((name, Aggregate::from_proto(value)?)))
                    .collect::<Result<_, WireError>>()?;
                Ok(SeriesPoint {
                    at: at(point.at),
                    values,
                })
            })
            .collect::<Result<_, WireError>>()?;
        Ok(Self {
            subject: MetricSubject::from_proto(required("series.subject", proto.subject)?)?,
            resolution: decode_resolution("series.resolution", proto.resolution)?,
            points,
        })
    }
}

impl IntoProto<pb::MetricSeries> for MetricSeries {
    fn into_proto(self) -> pb::MetricSeries {
        pb::MetricSeries {
            subject: Some(self.subject.into_proto()),
            resolution: encode_resolution(self.resolution),
            points: self
                .points
                .into_iter()
                .map(|point| pb::SeriesPoint {
                    at: point.at.as_millis(),
                    values: point
                        .values
                        .into_iter()
                        .map(|(name, value)| (name, value.into_proto()))
                        .collect(),
                })
                .collect(),
        }
    }
}

impl FromProto<pb::ServiceHealth> for ServiceHealth {
    fn from_proto(proto: pb::ServiceHealth) -> Result<Self, WireError> {
        Ok(Self {
            service: service("health.service", proto.service)?,
            state: decode_health_state("health.state", proto.state)?,
            since: at(proto.since),
            last_checked: proto.last_checked.map(at),
            last_error: proto.last_error,
            consecutive_failures: proto.consecutive_failures,
            restarts: proto.restarts,
            crash_looping: proto.crash_looping,
        })
    }
}

impl IntoProto<pb::ServiceHealth> for ServiceHealth {
    fn into_proto(self) -> pb::ServiceHealth {
        pb::ServiceHealth {
            service: Some(self.service.into_proto()),
            state: encode_health_state(self.state),
            since: self.since.as_millis(),
            last_checked: self.last_checked.map(Timestamp::as_millis),
            last_error: self.last_error,
            consecutive_failures: self.consecutive_failures,
            restarts: self.restarts,
            crash_looping: self.crash_looping,
        }
    }
}

impl FromProto<pb::HealthReport> for Vec<ServiceHealth> {
    fn from_proto(proto: pb::HealthReport) -> Result<Self, WireError> {
        decode_all(proto.services)
    }
}

impl IntoProto<pb::HealthReport> for Vec<ServiceHealth> {
    fn into_proto(self) -> pb::HealthReport {
        pb::HealthReport {
            services: encode_all(self),
        }
    }
}
