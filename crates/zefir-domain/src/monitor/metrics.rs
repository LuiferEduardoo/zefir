//! Metric samples, the in-memory ring buffer and 1-minute rollups.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::str::FromStr;
use std::time::Duration;

use crate::ports::{ContainerStats, HostMetrics};
use crate::{ServiceId, Timestamp, ValidationError};

/// Well-known metric names.
pub mod names {
    /// CPU usage, percent (host: of all cores; service: of one core).
    pub const CPU_PERCENT: &str = "cpu_percent";
    /// Host memory in use (total minus available), bytes.
    pub const MEMORY_USED_BYTES: &str = "memory_used_bytes";
    /// Host memory, bytes.
    pub const MEMORY_TOTAL_BYTES: &str = "memory_total_bytes";
    /// Host memory in use, percent.
    pub const MEMORY_PERCENT: &str = "memory_percent";
    /// Load average over 1 minute.
    pub const LOAD_1: &str = "load_1";
    /// Load average over 5 minutes.
    pub const LOAD_5: &str = "load_5";
    /// Load average over 15 minutes.
    pub const LOAD_15: &str = "load_15";
    /// Bytes received per second.
    pub const NET_RX_BYTES_PER_SEC: &str = "net_rx_bytes_per_sec";
    /// Bytes sent per second.
    pub const NET_TX_BYTES_PER_SEC: &str = "net_tx_bytes_per_sec";
    /// Prefix of per-mount disk usage in percent: `disk_used_percent:<mount>`.
    pub const DISK_USED_PERCENT: &str = "disk_used_percent";
    /// Prefix of per-mount used bytes: `disk_used_bytes:<mount>`.
    pub const DISK_USED_BYTES: &str = "disk_used_bytes";
    /// Container memory in use, bytes.
    pub const MEMORY_USAGE_BYTES: &str = "memory_usage_bytes";
    /// Container memory limit, bytes.
    pub const MEMORY_LIMIT_BYTES: &str = "memory_limit_bytes";
    /// Bytes received since the container started.
    pub const NET_RX_BYTES: &str = "net_rx_bytes";
    /// Bytes sent since the container started.
    pub const NET_TX_BYTES: &str = "net_tx_bytes";
    /// Bytes read from block devices since the container started.
    pub const BLOCK_READ_BYTES: &str = "block_read_bytes";
    /// Bytes written to block devices since the container started.
    pub const BLOCK_WRITE_BYTES: &str = "block_write_bytes";
    /// Processes in the container.
    pub const PIDS: &str = "pids";
    /// Host CPU time in user space, percent of all CPU time.
    pub const CPU_USER_PERCENT: &str = "cpu_user_percent";
    /// Host CPU time in the kernel, percent.
    pub const CPU_SYSTEM_PERCENT: &str = "cpu_system_percent";
    /// Host CPU time waiting for I/O, percent.
    pub const CPU_IOWAIT_PERCENT: &str = "cpu_iowait_percent";
    /// Host CPU time stolen by the hypervisor, percent.
    pub const CPU_STEAL_PERCENT: &str = "cpu_steal_percent";
    /// Host page cache and buffers, bytes.
    pub const MEMORY_CACHED_BYTES: &str = "memory_cached_bytes";
    /// Host swap space, bytes.
    pub const SWAP_TOTAL_BYTES: &str = "swap_total_bytes";
    /// Host swap in use, bytes.
    pub const SWAP_USED_BYTES: &str = "swap_used_bytes";
    /// Bytes read per second from whole physical disks.
    pub const DISK_READ_BYTES_PER_SEC: &str = "disk_read_bytes_per_sec";
    /// Bytes written per second to whole physical disks.
    pub const DISK_WRITE_BYTES_PER_SEC: &str = "disk_write_bytes_per_sec";
    /// Open file handles on the host.
    pub const OPEN_FDS: &str = "open_fds";
    /// Processes and threads on the host.
    pub const PROCESSES: &str = "processes";
    /// Runnable processes and threads on the host.
    pub const PROCESSES_RUNNING: &str = "processes_running";
    /// Container memory in use, percent of its limit (the host's memory when it
    /// has none).
    pub const MEMORY_LIMIT_PERCENT: &str = "memory_limit_percent";
    /// How many times Docker restarted the container.
    pub const RESTARTS: &str = "restarts";
}

/// What a metric describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MetricSubject {
    /// The node itself.
    Host,
    /// The live container of a service.
    Service(ServiceId),
}

impl fmt::Display for MetricSubject {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host => f.write_str("host"),
            Self::Service(id) => write!(f, "service:{id}"),
        }
    }
}

impl FromStr for MetricSubject {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "host" {
            return Ok(Self::Host);
        }
        s.strip_prefix("service:")
            .ok_or_else(|| {
                ValidationError::new("metric subject", s, "expected host or service:<id>")
            })?
            .parse()
            .map(Self::Service)
    }
}

/// Metric values by name.
pub type MetricValues = BTreeMap<String, f64>;

/// The values of every metric of one subject at one instant.
#[derive(Debug, Clone, PartialEq)]
pub struct Sample {
    /// When the values were read.
    pub at: Timestamp,
    /// Values by metric name.
    pub values: MetricValues,
}

#[allow(clippy::cast_precision_loss)] // Byte counts beyond 2^53 lose precision only.
fn float(value: u64) -> f64 {
    value as f64
}

impl Sample {
    /// The metrics of a host snapshot.
    #[must_use]
    pub fn from_host(m: &HostMetrics) -> Self {
        let mut values = MetricValues::from([
            (names::CPU_PERCENT.to_owned(), m.cpu_percent),
            (
                names::MEMORY_USED_BYTES.to_owned(),
                float(m.memory_used_bytes),
            ),
            (
                names::MEMORY_TOTAL_BYTES.to_owned(),
                float(m.memory_total_bytes),
            ),
            (names::MEMORY_PERCENT.to_owned(), m.memory_percent()),
            (names::LOAD_1.to_owned(), m.load_average[0]),
            (names::LOAD_5.to_owned(), m.load_average[1]),
            (names::LOAD_15.to_owned(), m.load_average[2]),
            (
                names::NET_RX_BYTES_PER_SEC.to_owned(),
                m.network_rx_bytes_per_sec,
            ),
            (
                names::NET_TX_BYTES_PER_SEC.to_owned(),
                m.network_tx_bytes_per_sec,
            ),
        ]);
        let d = &m.details;
        for (name, value) in [
            (names::CPU_USER_PERCENT, Some(d.cpu_user_percent)),
            (names::CPU_SYSTEM_PERCENT, Some(d.cpu_system_percent)),
            (names::CPU_IOWAIT_PERCENT, Some(d.cpu_iowait_percent)),
            (names::CPU_STEAL_PERCENT, Some(d.cpu_steal_percent)),
            (
                names::MEMORY_CACHED_BYTES,
                Some(float(d.memory_cached_bytes)),
            ),
            (names::SWAP_TOTAL_BYTES, Some(float(d.swap_total_bytes))),
            (names::SWAP_USED_BYTES, Some(float(d.swap_used_bytes))),
            (names::DISK_READ_BYTES_PER_SEC, d.disk_read_bytes_per_sec),
            (names::DISK_WRITE_BYTES_PER_SEC, d.disk_write_bytes_per_sec),
            (names::OPEN_FDS, d.open_fds.map(float)),
            (names::PROCESSES, d.processes.map(float)),
            (names::PROCESSES_RUNNING, d.processes_running.map(float)),
        ] {
            if let Some(value) = value {
                values.insert(name.to_owned(), value);
            }
        }
        for interface in &d.interfaces {
            values.insert(
                format!("{}:{}", names::NET_RX_BYTES_PER_SEC, interface.name),
                interface.rx_bytes_per_sec,
            );
            values.insert(
                format!("{}:{}", names::NET_TX_BYTES_PER_SEC, interface.name),
                interface.tx_bytes_per_sec,
            );
        }
        for disk in &m.disks {
            values.insert(
                format!("{}:{}", names::DISK_USED_PERCENT, disk.mount),
                disk.used_percent(),
            );
            values.insert(
                format!("{}:{}", names::DISK_USED_BYTES, disk.mount),
                float(disk.used_bytes),
            );
        }
        Self { at: m.at, values }
    }

    /// The metrics of a container stats sample.
    #[must_use]
    pub fn from_container(at: Timestamp, s: &ContainerStats) -> Self {
        let mut values = MetricValues::from([
            (names::CPU_PERCENT.to_owned(), s.cpu_percent),
            (
                names::MEMORY_USAGE_BYTES.to_owned(),
                float(s.memory_usage_bytes),
            ),
            (
                names::MEMORY_LIMIT_BYTES.to_owned(),
                float(s.memory_limit_bytes),
            ),
            (names::NET_RX_BYTES.to_owned(), float(s.network_rx_bytes)),
            (names::NET_TX_BYTES.to_owned(), float(s.network_tx_bytes)),
            (
                names::BLOCK_READ_BYTES.to_owned(),
                float(s.block_read_bytes),
            ),
            (
                names::BLOCK_WRITE_BYTES.to_owned(),
                float(s.block_write_bytes),
            ),
            (names::PIDS.to_owned(), float(s.pids)),
        ]);
        if s.memory_limit_bytes > 0 {
            values.insert(
                names::MEMORY_LIMIT_PERCENT.to_owned(),
                float(s.memory_usage_bytes) / float(s.memory_limit_bytes) * 100.0,
            );
        }
        Self { at, values }
    }
}

/// The most recent samples of one subject, oldest first, bounded in count.
#[derive(Debug, Clone, PartialEq)]
pub struct SampleRing {
    capacity: usize,
    samples: VecDeque<Sample>,
}

impl SampleRing {
    /// A ring keeping at most `capacity` samples (at least one).
    #[must_use]
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(1),
            samples: VecDeque::new(),
        }
    }

    /// The capacity that covers `retention` at one sample per `interval`.
    #[must_use]
    pub fn capacity_for(retention: Duration, interval: Duration) -> usize {
        let interval = interval.as_millis().max(1);
        usize::try_from(retention.as_millis().div_ceil(interval)).unwrap_or(usize::MAX)
    }

    /// Appends a sample, dropping the oldest one when full.
    pub fn push(&mut self, sample: Sample) {
        if self.samples.len() == self.capacity {
            self.samples.pop_front();
        }
        self.samples.push_back(sample);
    }

    /// Samples with `from <= at <= to`, oldest first.
    pub fn range(&self, from: Timestamp, to: Timestamp) -> impl Iterator<Item = &Sample> {
        self.samples
            .iter()
            .filter(move |s| s.at >= from && s.at <= to)
    }

    /// The oldest retained sample.
    #[must_use]
    pub fn oldest(&self) -> Option<&Sample> {
        self.samples.front()
    }

    /// The newest sample.
    #[must_use]
    pub fn latest(&self) -> Option<&Sample> {
        self.samples.back()
    }

    /// Number of retained samples.
    #[must_use]
    pub fn len(&self) -> usize {
        self.samples.len()
    }

    /// `true` if empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.samples.is_empty()
    }
}

/// Minimum, maximum and average of a set of values.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Aggregate {
    /// Smallest value.
    pub min: f64,
    /// Largest value.
    pub max: f64,
    /// Mean value.
    pub avg: f64,
    /// Number of values.
    pub samples: u32,
}

impl Aggregate {
    /// The aggregate of a single value.
    #[must_use]
    pub fn single(value: f64) -> Self {
        Self {
            min: value,
            max: value,
            avg: value,
            samples: 1,
        }
    }

    fn add(&mut self, value: f64) {
        let n = f64::from(self.samples);
        self.min = self.min.min(value);
        self.max = self.max.max(value);
        self.avg = (self.avg * n + value) / (n + 1.0);
        self.samples = self.samples.saturating_add(1);
    }
}

/// The aggregate of one metric of one subject over one bucket (one minute).
#[derive(Debug, Clone, PartialEq)]
pub struct Rollup {
    /// What the metric describes.
    pub subject: MetricSubject,
    /// Metric name.
    pub metric: String,
    /// Start of the bucket (a multiple of the bucket length since the epoch).
    pub bucket_start: Timestamp,
    /// The aggregate.
    pub value: Aggregate,
}

/// Folds samples into fixed-length buckets and emits each bucket's rollups once
/// a sample of a later bucket arrives (or on [`Self::flush`]).
#[derive(Debug, Clone, PartialEq)]
pub struct RollupAccumulator {
    bucket: Duration,
    open: BTreeMap<MetricSubject, (Timestamp, BTreeMap<String, Aggregate>)>,
}

impl RollupAccumulator {
    /// The bucket length used for persisted rollups.
    pub const MINUTE: Duration = Duration::from_secs(60);

    /// An accumulator with `bucket`-long buckets.
    #[must_use]
    pub fn new(bucket: Duration) -> Self {
        Self {
            bucket: bucket.max(Duration::from_millis(1)),
            open: BTreeMap::new(),
        }
    }

    /// The start of the bucket containing `at`.
    #[must_use]
    pub fn bucket_start(&self, at: Timestamp) -> Timestamp {
        let len = i64::try_from(self.bucket.as_millis()).unwrap_or(i64::MAX);
        Timestamp::from_millis(at.as_millis().div_euclid(len) * len)
    }

    /// Adds a sample; returns the rollups of the bucket it closed, if any.
    pub fn add(&mut self, subject: MetricSubject, sample: &Sample) -> Vec<Rollup> {
        let start = self.bucket_start(sample.at);
        let mut closed = Vec::new();
        if let Some((open_start, _)) = self.open.get(&subject)
            && *open_start != start
            && let Some(done) = self.open.remove(&subject)
        {
            closed = Self::rollups(subject, done);
        }
        let (_, aggregates) = self
            .open
            .entry(subject)
            .or_insert_with(|| (start, BTreeMap::new()));
        for (metric, value) in &sample.values {
            aggregates
                .entry(metric.clone())
                .and_modify(|a| a.add(*value))
                .or_insert_with(|| Aggregate::single(*value));
        }
        closed
    }

    /// Closes every open bucket (on shutdown) and returns their rollups.
    pub fn flush(&mut self) -> Vec<Rollup> {
        std::mem::take(&mut self.open)
            .into_iter()
            .flat_map(|(subject, bucket)| Self::rollups(subject, bucket))
            .collect()
    }

    /// Closes the open bucket of a subject that is gone (a removed service).
    pub fn close(&mut self, subject: MetricSubject) -> Vec<Rollup> {
        self.open
            .remove(&subject)
            .map(|bucket| Self::rollups(subject, bucket))
            .unwrap_or_default()
    }

    /// Subjects with an open bucket.
    pub fn subjects(&self) -> impl Iterator<Item = &MetricSubject> {
        self.open.keys()
    }

    fn rollups(
        subject: MetricSubject,
        (bucket_start, aggregates): (Timestamp, BTreeMap<String, Aggregate>),
    ) -> Vec<Rollup> {
        aggregates
            .into_iter()
            .map(|(metric, value)| Rollup {
                subject,
                metric,
                bucket_start,
                value,
            })
            .collect()
    }
}

/// The granularity of a metric query.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Resolution {
    /// Every sample from the in-memory ring buffer.
    Raw,
    /// Persisted 1-minute rollups.
    Minute,
}

impl Resolution {
    /// Stable string form (`raw`, `1m`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::Minute => "1m",
        }
    }
}

impl FromStr for Resolution {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "raw" => Ok(Self::Raw),
            "1m" => Ok(Self::Minute),
            _ => Err(ValidationError::new("resolution", s, "expected raw or 1m")),
        }
    }
}

/// A metric query: one subject, a time range and an optional resolution (`None`
/// picks raw samples when the ring buffer covers the range, rollups otherwise).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MetricsQuery {
    /// What to read.
    pub subject: MetricSubject,
    /// Range start (inclusive).
    pub from: Timestamp,
    /// Range end (inclusive).
    pub to: Timestamp,
    /// Requested resolution.
    pub resolution: Option<Resolution>,
}

/// One point of a [`MetricSeries`]: every metric aggregated at one instant (raw)
/// or over one bucket (rollups; `at` is the bucket start).
#[derive(Debug, Clone, PartialEq)]
pub struct SeriesPoint {
    /// Instant or bucket start.
    pub at: Timestamp,
    /// Aggregates by metric name (`min == max == avg` for raw samples).
    pub values: BTreeMap<String, Aggregate>,
}

/// The answer to a [`MetricsQuery`].
#[derive(Debug, Clone, PartialEq)]
pub struct MetricSeries {
    /// What was read.
    pub subject: MetricSubject,
    /// The resolution that was used.
    pub resolution: Resolution,
    /// Points, oldest first.
    pub points: Vec<SeriesPoint>,
}

impl MetricSeries {
    /// A raw series from ring-buffer samples.
    pub fn from_samples<'a>(
        subject: MetricSubject,
        samples: impl IntoIterator<Item = &'a Sample>,
    ) -> Self {
        let points = samples
            .into_iter()
            .map(|s| SeriesPoint {
                at: s.at,
                values: s
                    .values
                    .iter()
                    .map(|(k, v)| (k.clone(), Aggregate::single(*v)))
                    .collect(),
            })
            .collect();
        Self {
            subject,
            resolution: Resolution::Raw,
            points,
        }
    }

    /// A 1-minute series from rollups (in any order).
    #[must_use]
    pub fn from_rollups(subject: MetricSubject, rollups: Vec<Rollup>) -> Self {
        let mut points: BTreeMap<Timestamp, BTreeMap<String, Aggregate>> = BTreeMap::new();
        for rollup in rollups.into_iter().filter(|r| r.subject == subject) {
            points
                .entry(rollup.bucket_start)
                .or_default()
                .insert(rollup.metric, rollup.value);
        }
        Self {
            subject,
            resolution: Resolution::Minute,
            points: points
                .into_iter()
                .map(|(at, values)| SeriesPoint { at, values })
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(secs: i64, cpu: f64) -> Sample {
        Sample {
            at: Timestamp::from_millis(secs * 1_000),
            values: MetricValues::from([(names::CPU_PERCENT.to_owned(), cpu)]),
        }
    }

    fn host() -> HostMetrics {
        HostMetrics {
            at: Timestamp::from_millis(1_000),
            cpu_percent: 40.0,
            memory_total_bytes: 1_000,
            memory_used_bytes: 250,
            load_average: [1.0, 0.5, 0.25],
            disks: vec![],
            network_rx_bytes: 0,
            network_tx_bytes: 0,
            network_rx_bytes_per_sec: 10.0,
            network_tx_bytes_per_sec: 20.0,
            details: crate::ports::HostDetails {
                cpu_user_percent: 30.0,
                cpu_system_percent: 8.0,
                cpu_iowait_percent: 1.5,
                cpu_steal_percent: 0.5,
                memory_cached_bytes: 400,
                swap_total_bytes: 2_000,
                swap_used_bytes: 100,
                interfaces: vec![crate::ports::InterfaceRate {
                    name: "eth0".into(),
                    rx_bytes_per_sec: 10.0,
                    tx_bytes_per_sec: 20.0,
                }],
                disk_read_bytes_per_sec: Some(4_096.0),
                disk_write_bytes_per_sec: None,
                open_fds: Some(1_234),
                processes: Some(300),
                processes_running: Some(2),
            },
        }
    }

    #[test]
    fn host_samples_name_every_reported_figure() {
        let values = Sample::from_host(&host()).values;
        for (name, value) in [
            (names::CPU_USER_PERCENT, 30.0),
            (names::CPU_SYSTEM_PERCENT, 8.0),
            (names::CPU_IOWAIT_PERCENT, 1.5),
            (names::CPU_STEAL_PERCENT, 0.5),
            (names::MEMORY_CACHED_BYTES, 400.0),
            (names::SWAP_TOTAL_BYTES, 2_000.0),
            (names::SWAP_USED_BYTES, 100.0),
            (names::DISK_READ_BYTES_PER_SEC, 4_096.0),
            (names::OPEN_FDS, 1_234.0),
            (names::PROCESSES, 300.0),
            (names::PROCESSES_RUNNING, 2.0),
            ("net_rx_bytes_per_sec:eth0", 10.0),
            ("net_tx_bytes_per_sec:eth0", 20.0),
            (names::MEMORY_PERCENT, 25.0),
        ] {
            assert!((values[name] - value).abs() < f64::EPSILON, "{name}");
        }
        assert!(
            !values.contains_key(names::DISK_WRITE_BYTES_PER_SEC),
            "an unknown figure is absent, never zero"
        );
    }

    #[test]
    fn container_samples_add_the_share_of_the_limit() {
        let stats = ContainerStats {
            memory_usage_bytes: 256,
            memory_limit_bytes: 1_024,
            ..ContainerStats::default()
        };
        let values = Sample::from_container(Timestamp::EPOCH, &stats).values;
        assert!((values[names::MEMORY_LIMIT_PERCENT] - 25.0).abs() < f64::EPSILON);
        let unlimited = Sample::from_container(Timestamp::EPOCH, &ContainerStats::default());
        assert!(!unlimited.values.contains_key(names::MEMORY_LIMIT_PERCENT));
    }

    #[test]
    fn subjects_round_trip() {
        let id = ServiceId::generate();
        for subject in [MetricSubject::Host, MetricSubject::Service(id)] {
            assert_eq!(
                subject.to_string().parse::<MetricSubject>().unwrap(),
                subject
            );
        }
        assert!("node".parse::<MetricSubject>().is_err());
        assert!("service:nope".parse::<MetricSubject>().is_err());
    }

    #[test]
    fn the_ring_keeps_the_most_recent_samples() {
        assert_eq!(
            SampleRing::capacity_for(Duration::from_secs(3_600), Duration::from_secs(5)),
            720
        );
        let mut ring = SampleRing::new(3);
        for s in 0..5 {
            ring.push(sample(s, f64::from(u8::try_from(s).unwrap())));
        }
        assert_eq!(ring.len(), 3);
        assert_eq!(ring.oldest().unwrap().at.as_millis(), 2_000);
        assert_eq!(ring.latest().unwrap().at.as_millis(), 4_000);
        let range: Vec<_> = ring
            .range(Timestamp::from_millis(3_000), Timestamp::from_millis(9_000))
            .collect();
        assert_eq!(range.len(), 2);
    }

    #[test]
    fn rollups_aggregate_one_minute_buckets() {
        let mut acc = RollupAccumulator::new(RollupAccumulator::MINUTE);
        let host = MetricSubject::Host;
        assert_eq!(acc.add(host, &sample(60, 10.0)), vec![]);
        assert_eq!(acc.add(host, &sample(90, 30.0)), vec![]);
        assert_eq!(acc.add(host, &sample(119, 20.0)), vec![]);
        let closed = acc.add(host, &sample(120, 50.0));
        assert_eq!(closed.len(), 1);
        let rollup = &closed[0];
        assert_eq!(rollup.bucket_start.as_millis(), 60_000);
        assert_eq!(rollup.metric, names::CPU_PERCENT);
        assert!((rollup.value.min - 10.0).abs() < f64::EPSILON);
        assert!((rollup.value.max - 30.0).abs() < f64::EPSILON);
        assert!((rollup.value.avg - 20.0).abs() < 1e-9);
        assert_eq!(rollup.value.samples, 3);
        // Subjects are independent; flush closes the rest.
        let svc = MetricSubject::Service(ServiceId::generate());
        assert_eq!(acc.add(svc, &sample(121, 1.0)), vec![]);
        let flushed = acc.flush();
        assert_eq!(flushed.len(), 2);
        assert_eq!(acc.flush(), vec![]);
    }

    #[test]
    fn series_group_rollups_by_bucket() {
        let host = MetricSubject::Host;
        let rollup = |bucket: i64, metric: &str, v: f64| Rollup {
            subject: host,
            metric: metric.to_owned(),
            bucket_start: Timestamp::from_millis(bucket),
            value: Aggregate::single(v),
        };
        let series = MetricSeries::from_rollups(
            host,
            vec![
                rollup(60_000, "b", 2.0),
                rollup(0, "a", 1.0),
                rollup(60_000, "a", 3.0),
            ],
        );
        assert_eq!(series.resolution, Resolution::Minute);
        assert_eq!(series.points.len(), 2);
        assert_eq!(series.points[1].values.len(), 2);
        let raw = MetricSeries::from_samples(host, &[sample(1, 5.0)]);
        assert_eq!(raw.resolution, Resolution::Raw);
        assert_eq!(raw.points[0].values[names::CPU_PERCENT].samples, 1);
        assert_eq!("1m".parse::<Resolution>().unwrap(), Resolution::Minute);
        assert!("5m".parse::<Resolution>().is_err());
    }
}
