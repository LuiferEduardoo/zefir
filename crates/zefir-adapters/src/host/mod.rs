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
//! - Load: `/proc/loadavg`, which also gives the runnable and total tasks.
//! - Details: CPU time per mode (`/proc/stat`), page cache and swap
//!   (`/proc/meminfo`), traffic per physical interface (at most
//!   [`MAX_INTERFACES`]), disk I/O summed over whole physical disks
//!   (`/proc/diskstats`, partitions and device-mapper volumes skipped so
//!   nothing is counted twice) and open file handles (`/proc/sys/fs/file-nr`).
//!   The optional files may be missing (the figures are then absent).
//!
//! Every figure comes from files the kernel keeps up to date: one snapshot is a
//! handful of small reads, no process scan.
//!
//! The `/proc` root is configurable so Zefir can read the host's `/proc` when it
//! runs in a container (mount it read-only, for example at `/host/proc`).

mod parse;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use async_trait::async_trait;
use zefir_domain::Timestamp;
use zefir_domain::ports::{
    Clock, DiskUsage, HostDetails, HostMetrics, InterfaceRate, MetricsError, MetricsSource,
};

pub use parse::{
    CpuModes, CpuTimes, DiskIo, MemoryExtra, NetTotals, cpu_modes, cpu_percent, parse_cpu,
    parse_diskstats, parse_file_nr, parse_loadavg, parse_loadavg_tasks, parse_meminfo,
    parse_meminfo_extra, parse_net_dev, parse_net_dev_interfaces,
};

/// Interfaces reported one by one, at most (the first ones by name): bounds the
/// number of series on hosts with many physical interfaces.
pub const MAX_INTERFACES: usize = 8;

/// Counters remembered between snapshots to compute rates.
#[derive(Debug, Clone)]
struct Previous {
    at: Timestamp,
    cpu: CpuTimes,
    net: NetTotals,
    interfaces: Vec<(String, NetTotals)>,
    disk_io: Option<DiskIo>,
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
    memory_extra: MemoryExtra,
    load: [f64; 3],
    tasks: Option<(u64, u64)>,
    net: NetTotals,
    interfaces: Vec<(String, NetTotals)>,
    disk_io: Option<DiskIo>,
    open_fds: Option<u64>,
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
        let meminfo = read(&proc_root.join("meminfo"))?;
        let memory = parse_meminfo(&meminfo).ok_or_else(|| malformed("meminfo"))?;
        let loadavg = read(&proc_root.join("loadavg"))?;
        let load = parse_loadavg(&loadavg).ok_or_else(|| malformed("loadavg"))?;
        let mut interfaces = parse_net_dev_interfaces(&read(&proc_root.join("net/dev"))?);
        let net = interfaces
            .iter()
            .fold(NetTotals::default(), |acc, (_, n)| NetTotals {
                rx_bytes: acc.rx_bytes.saturating_add(n.rx_bytes),
                tx_bytes: acc.tx_bytes.saturating_add(n.tx_bytes),
            });
        interfaces.truncate(MAX_INTERFACES);
        let optional = |file: &str| std::fs::read_to_string(proc_root.join(file)).ok();
        let disks = mounts
            .iter()
            .map(|m| disk_usage(m))
            .collect::<Result<_, _>>()?;
        Ok(Raw {
            cpu,
            memory,
            memory_extra: parse_meminfo_extra(&meminfo),
            load,
            tasks: parse_loadavg_tasks(&loadavg),
            net,
            interfaces,
            disk_io: optional("diskstats").map(|s| parse_diskstats(&s)),
            open_fds: optional("sys/fs/file-nr").and_then(|s| parse_file_nr(&s)),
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
                interfaces: raw.interfaces.clone(),
                disk_io: raw.disk_io,
            });
        let seconds = previous
            .as_ref()
            .map_or(0.0, |p| at.duration_since(p.at).as_secs_f64());
        let (cpu, modes, rx_rate, tx_rate) =
            previous
                .as_ref()
                .map_or((0.0, CpuModes::default(), 0.0, 0.0), |p| {
                    (
                        cpu_percent(p.cpu, raw.cpu),
                        cpu_modes(p.cpu, raw.cpu),
                        rate(raw.net.rx_bytes, p.net.rx_bytes, seconds),
                        rate(raw.net.tx_bytes, p.net.tx_bytes, seconds),
                    )
                });
        let interfaces = raw
            .interfaces
            .iter()
            .map(|(name, now)| {
                let before = previous
                    .as_ref()
                    .and_then(|p| p.interfaces.iter().find(|(n, _)| n == name))
                    .map(|(_, totals)| *totals);
                InterfaceRate {
                    name: name.clone(),
                    rx_bytes_per_sec: before
                        .map_or(0.0, |b| rate(now.rx_bytes, b.rx_bytes, seconds)),
                    tx_bytes_per_sec: before
                        .map_or(0.0, |b| rate(now.tx_bytes, b.tx_bytes, seconds)),
                }
            })
            .collect();
        let disk_rates = raw.disk_io.map(|now| {
            previous
                .as_ref()
                .and_then(|p| p.disk_io)
                .map_or((0.0, 0.0), |before| {
                    (
                        rate(now.read_bytes, before.read_bytes, seconds),
                        rate(now.written_bytes, before.written_bytes, seconds),
                    )
                })
        });
        let (total, available) = raw.memory;
        let details = HostDetails {
            cpu_user_percent: modes.user,
            cpu_system_percent: modes.system,
            cpu_iowait_percent: modes.iowait,
            cpu_steal_percent: modes.steal,
            memory_cached_bytes: raw.memory_extra.cached,
            swap_total_bytes: raw.memory_extra.swap_total,
            swap_used_bytes: raw.memory_extra.swap_used,
            interfaces,
            disk_read_bytes_per_sec: disk_rates.map(|(r, _)| r),
            disk_write_bytes_per_sec: disk_rates.map(|(_, w)| w),
            open_fds: raw.open_fds,
            processes: raw.tasks.map(|(_, total)| total),
            processes_running: raw.tasks.map(|(running, _)| running),
        };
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
            details,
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
        std::fs::create_dir_all(dir.join("sys/fs")).unwrap();
        std::fs::write(dir.join("sys/fs/file-nr"), format!("{} 0 1000\n", rx / 100)).unwrap();
        std::fs::write(
            dir.join("diskstats"),
            format!(
                "   8 0 sda 1 0 {} 0 1 0 {} 0 0 0 0\n   8 1 sda1 1 0 99999 0 1 0 99999 0 0 0 0\n",
                rx / 512,
                rx / 256
            ),
        )
        .unwrap();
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

        let d = &second.details;
        assert!((d.cpu_user_percent - 50.0 / 2.0).abs() < 1e-9, "{d:?}");
        assert!((d.cpu_system_percent - 25.0).abs() < 1e-9);
        assert_eq!(d.interfaces.len(), 1);
        assert_eq!(d.interfaces[0].name, "eth0");
        assert!((d.interfaces[0].rx_bytes_per_sec - 2_000.0).abs() < 1e-9);
        // diskstats: 1_000/512 → 9 sectors read, then 5_000/512 → 9765… sectors;
        // the partition sda1 is never counted.
        let read = (5_000 / 512 - 1_000 / 512) * 512;
        let written = (5_000 / 256 - 1_000 / 256) * 512;
        assert_eq!(d.disk_read_bytes_per_sec, Some(f64::from(read) / 2.0));
        assert_eq!(d.disk_write_bytes_per_sec, Some(f64::from(written) / 2.0));
        assert_eq!(d.open_fds, Some(50));
        assert_eq!((d.processes, d.processes_running), (Some(100), Some(1)));
        assert_eq!(first.details.disk_read_bytes_per_sec, Some(0.0));
    }

    #[tokio::test]
    async fn optional_files_may_be_missing() {
        let dir = tempfile::tempdir().unwrap();
        let clock = Arc::new(ManualClock::new(Timestamp::EPOCH));
        fake_proc(dir.path(), "cpu 1 1 1 1\n", 0);
        std::fs::remove_file(dir.path().join("diskstats")).unwrap();
        std::fs::remove_file(dir.path().join("sys/fs/file-nr")).unwrap();
        let source = ProcHostMetrics::new(dir.path(), vec![], clock);
        let m = source.host_metrics().await.unwrap();
        assert_eq!(m.details.disk_read_bytes_per_sec, None);
        assert_eq!(m.details.open_fds, None);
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
