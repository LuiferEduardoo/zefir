//! Host metrics read from `/proc` and `statvfs` (feature `host`).
//!
//! - CPU: the delta of the aggregate `cpu` line of `/proc/stat` between two
//!   snapshots (`idle + iowait` counts as idle; `guest` time is already part of
//!   `user`).
//! - Memory: `/proc/meminfo`; used = `MemTotal - MemAvailable`.
//! - Disks: `statvfs` of each configured mount point; percentages are relative to
//!   the space usable by unprivileged users, like `df`.
//! - Network: `/proc/net/dev`, summing physical interfaces only (loopback, `veth*`,
//!   `docker*`, `br-*` and other virtual bridges are skipped so container traffic is
//!   not counted twice); rates are deltas between snapshots.
//! - Load: `/proc/loadavg`.
//!
//! The `/proc` root is configurable so Zefir can read the host's `/proc` when it
//! runs in a container (mount it read-only, for example at `/host/proc`).

mod parse;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use zefir_domain::Timestamp;
use zefir_domain::ports::{Clock, DiskUsage, HostMetrics, MetricsError, MetricsSource};

pub use parse::{
    CpuTimes, NetTotals, cpu_percent, parse_cpu, parse_loadavg, parse_meminfo, parse_net_dev,
};

/// Counters remembered between snapshots to compute rates.
#[derive(Debug, Clone, Copy)]
struct Previous {
    at: Timestamp,
    cpu: CpuTimes,
    net: NetTotals,
}

/// [`MetricsSource`] over `/proc` and `statvfs`.
pub struct ProcHostMetrics {
    proc_root: PathBuf,
    mounts: Vec<String>,
    clock: Arc<dyn Clock>,
    previous: Mutex<Option<Previous>>,
}

impl std::fmt::Debug for ProcHostMetrics {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProcHostMetrics")
            .field("proc_root", &self.proc_root)
            .field("mounts", &self.mounts)
            .finish_non_exhaustive()
    }
}

/// Everything read in one snapshot, before rates are computed.
struct Raw {
    cpu: CpuTimes,
    memory: (u64, u64),
    load: [f64; 3],
    net: NetTotals,
    disks: Vec<DiskUsage>,
}

fn read(path: &Path) -> Result<String, MetricsError> {
    std::fs::read_to_string(path)
        .map_err(|e| MetricsError(format!("cannot read {}: {e}", path.display())))
}

fn malformed(file: &str) -> MetricsError {
    MetricsError(format!("unexpected format of {file}"))
}

fn disk_usage(mount: &str) -> Result<DiskUsage, MetricsError> {
    let stat = rustix::fs::statvfs(mount)
        .map_err(|e| MetricsError(format!("statvfs({mount}) failed: {e}")))?;
    let block = stat.f_frsize.max(1);
    Ok(DiskUsage {
        mount: mount.to_owned(),
        total_bytes: stat.f_blocks.saturating_mul(block),
        used_bytes: stat
            .f_blocks
            .saturating_sub(stat.f_bfree)
            .saturating_mul(block),
        available_bytes: stat.f_bavail.saturating_mul(block),
    })
}

impl ProcHostMetrics {
    /// Reads `<proc_root>/{stat,meminfo,loadavg,net/dev}` and `statvfs` of each
    /// mount point.
    #[must_use]
    pub fn new(proc_root: impl Into<PathBuf>, mounts: Vec<String>, clock: Arc<dyn Clock>) -> Self {
        Self {
            proc_root: proc_root.into(),
            mounts,
            clock,
            previous: Mutex::new(None),
        }
    }

    fn read_raw(proc_root: &Path, mounts: &[String]) -> Result<Raw, MetricsError> {
        let cpu = parse_cpu(&read(&proc_root.join("stat"))?).ok_or_else(|| malformed("stat"))?;
        let memory = parse_meminfo(&read(&proc_root.join("meminfo"))?)
            .ok_or_else(|| malformed("meminfo"))?;
        let load = parse_loadavg(&read(&proc_root.join("loadavg"))?)
            .ok_or_else(|| malformed("loadavg"))?;
        let net = parse_net_dev(&read(&proc_root.join("net/dev"))?);
        let disks = mounts
            .iter()
            .map(|m| disk_usage(m))
            .collect::<Result<_, _>>()?;
        Ok(Raw {
            cpu,
            memory,
            load,
            net,
            disks,
        })
    }
}

#[allow(clippy::cast_precision_loss)] // Byte deltas over seconds fit f64 comfortably.
fn rate(current: u64, previous: u64, seconds: f64) -> f64 {
    if seconds <= 0.0 {
        return 0.0;
    }
    // Counters reset when an interface goes away: report zero, not garbage.
    current.saturating_sub(previous) as f64 / seconds
}

#[async_trait]
impl MetricsSource for ProcHostMetrics {
    async fn host_metrics(&self) -> Result<HostMetrics, MetricsError> {
        let proc_root = self.proc_root.clone();
        let mounts = self.mounts.clone();
        let raw = tokio::task::spawn_blocking(move || Self::read_raw(&proc_root, &mounts))
            .await
            .map_err(|e| MetricsError(format!("metrics reader panicked: {e}")))??;
        let at = self.clock.now();
        let previous = self
            .previous
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(Previous {
                at,
                cpu: raw.cpu,
                net: raw.net,
            });
        let (cpu, rx_rate, tx_rate) = previous.map_or((0.0, 0.0, 0.0), |p| {
            let seconds = at.duration_since(p.at).as_secs_f64();
            (
                cpu_percent(p.cpu, raw.cpu),
                rate(raw.net.rx_bytes, p.net.rx_bytes, seconds),
                rate(raw.net.tx_bytes, p.net.tx_bytes, seconds),
            )
        });
        let (total, available) = raw.memory;
        Ok(HostMetrics {
            at,
            cpu_percent: cpu,
            memory_total_bytes: total,
            memory_used_bytes: total.saturating_sub(available),
            load_average: raw.load,
            disks: raw.disks,
            network_rx_bytes: raw.net.rx_bytes,
            network_tx_bytes: raw.net.tx_bytes,
            network_rx_bytes_per_sec: rx_rate,
            network_tx_bytes_per_sec: tx_rate,
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use std::time::Duration;

    use zefir_domain::ports::ManualClock;

    use super::*;

    fn fake_proc(dir: &Path, stat: &str, rx: u64) {
        std::fs::create_dir_all(dir.join("net")).unwrap();
        std::fs::write(dir.join("stat"), stat).unwrap();
        std::fs::write(
            dir.join("meminfo"),
            "MemTotal: 1000 kB\nMemFree: 100 kB\nMemAvailable: 250 kB\n",
        )
        .unwrap();
        std::fs::write(dir.join("loadavg"), "0.50 0.25 0.10 1/100 42\n").unwrap();
        std::fs::write(
            dir.join("net/dev"),
            format!(
                "Inter-|Receive\n face |bytes\n  eth0: {rx} 0 0 0 0 0 0 0 2000 0 0 0 0 0 0 0\n"
            ),
        )
        .unwrap();
    }

    #[tokio::test]
    async fn computes_rates_between_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::new(Timestamp::from_millis(0)));
        fake_proc(dir.path(), "cpu 100 0 100 800 0 0 0 0 0 0\n", 1_000);
        let source = ProcHostMetrics::new(dir.path(), vec!["/".to_owned()], clock.clone());
        let first = source.host_metrics().await.unwrap();
        assert!(first.cpu_percent.abs() < f64::EPSILON);
        assert_eq!(first.memory_total_bytes, 1_024_000);
        assert_eq!(first.memory_used_bytes, 750 * 1_024);
        assert_eq!(first.disks.len(), 1);
        assert!(first.disks[0].total_bytes > 0);

        clock.advance(Duration::from_secs(2));
        fake_proc(dir.path(), "cpu 150 0 150 900 0 0 0 0 0 0\n", 5_000);
        let second = source.host_metrics().await.unwrap();
        assert!((second.cpu_percent - 50.0).abs() < 1e-9);
        assert!((second.network_rx_bytes_per_sec - 2_000.0).abs() < 1e-9);
        assert!(second.network_tx_bytes_per_sec.abs() < f64::EPSILON);
        assert!((second.load_average[0] - 0.5).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn reports_missing_files_and_mounts() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::new(Timestamp::EPOCH));
        let source = ProcHostMetrics::new(dir.path(), vec![], clock.clone());
        assert!(source.host_metrics().await.is_err());
        fake_proc(dir.path(), "cpu 1 1 1 1\n", 0);
        let source = ProcHostMetrics::new(dir.path(), vec!["/does/not/exist".into()], clock);
        let err = source.host_metrics().await.unwrap_err();
        assert!(err.to_string().contains("statvfs"));
    }

    #[tokio::test]
    async fn reads_the_real_host_read_only() {
        let clock = Arc::new(ManualClock::new(Timestamp::EPOCH));
        let source = ProcHostMetrics::new("/proc", vec!["/".to_owned()], clock);
        let m = source.host_metrics().await.unwrap();
        assert!(m.memory_total_bytes > 0);
        assert!(m.memory_used_bytes <= m.memory_total_bytes);
    }
}
