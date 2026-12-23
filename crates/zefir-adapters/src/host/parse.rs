//! Pure parsers for `/proc` files, tested against fixtures.

/// Aggregate CPU time counters from `/proc/stat`, in clock ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuTimes {
    /// Ticks spent idle (`idle + iowait`).
    pub idle: u64,
    /// All ticks (`user + nice + system + idle + iowait + irq + softirq + steal`).
    pub total: u64,
    /// Ticks in user space (`user + nice`, guests included).
    pub user: u64,
    /// Ticks in the kernel (`system + irq + softirq`).
    pub system: u64,
    /// Ticks idle while waiting for I/O.
    pub iowait: u64,
    /// Ticks stolen by the hypervisor.
    pub steal: u64,
}

/// CPU time per mode between two readings, in percent of all CPU time.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct CpuModes {
    /// User space (`user + nice`).
    pub user: f64,
    /// Kernel (`system + irq + softirq`).
    pub system: f64,
    /// Waiting for I/O.
    pub iowait: f64,
    /// Stolen by the hypervisor.
    pub steal: f64,
}

/// Parses the aggregate `cpu` line of `/proc/stat`.
#[must_use]
pub fn parse_cpu(stat: &str) -> Option<CpuTimes> {
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let fields: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    if fields.len() < 4 {
        return None;
    }
    // `guest` and `guest_nice` (fields 9 and 10) are already included in `user`
    // and `nice`.
    let counted = &fields[..fields.len().min(8)];
    let at = |i: usize| fields.get(i).copied().unwrap_or(0);
    let idle = at(3).saturating_add(at(4));
    Some(CpuTimes {
        idle,
        total: counted.iter().fold(0u64, |a, b| a.saturating_add(*b)),
        user: at(0).saturating_add(at(1)),
        system: at(2).saturating_add(at(5)).saturating_add(at(6)),
        iowait: at(4),
        steal: at(7),
    })
}

/// CPU time per mode between two readings (all `0.0` if no time passed).
#[must_use]
#[allow(clippy::cast_precision_loss)] // Tick deltas are far below 2^53.
pub fn cpu_modes(previous: CpuTimes, current: CpuTimes) -> CpuModes {
    let total = current.total.saturating_sub(previous.total);
    if total == 0 {
        return CpuModes::default();
    }
    let share =
        |cur: u64, prev: u64| cur.saturating_sub(prev).min(total) as f64 / total as f64 * 100.0;
    CpuModes {
        user: share(current.user, previous.user),
        system: share(current.system, previous.system),
        iowait: share(current.iowait, previous.iowait),
        steal: share(current.steal, previous.steal),
    }
}

/// CPU usage in percent between two readings (`0.0` if no time passed).
#[must_use]
#[allow(clippy::cast_precision_loss)] // Tick deltas are far below 2^53.
pub fn cpu_percent(previous: CpuTimes, current: CpuTimes) -> f64 {
    let total = current.total.saturating_sub(previous.total);
    if total == 0 {
        return 0.0;
    }
    let idle = current.idle.saturating_sub(previous.idle).min(total);
    (total - idle) as f64 / total as f64 * 100.0
}

/// Parses `/proc/meminfo` into `(total, available)` bytes. Falls back to
/// `MemFree + Buffers + Cached` on kernels without `MemAvailable` (< 3.14).
#[must_use]
pub fn parse_meminfo(meminfo: &str) -> Option<(u64, u64)> {
    let field = |name: &str| {
        meminfo.lines().find_map(|line| {
            let rest = line.strip_prefix(name)?.strip_prefix(':')?;
            let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
            Some(kib.saturating_mul(1_024))
        })
    };
    let total = field("MemTotal")?;
    let available = field("MemAvailable").or_else(|| {
        Some(
            field("MemFree")?
                .saturating_add(field("Buffers").unwrap_or(0))
                .saturating_add(field("Cached").unwrap_or(0)),
        )
    })?;
    Some((total, available.min(total)))
}

/// Page cache and swap from `/proc/meminfo`, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MemoryExtra {
    /// Page cache and buffers (`Cached + Buffers`): reclaimable, not counted as used.
    pub cached: u64,
    /// Swap space.
    pub swap_total: u64,
    /// Swap in use (`SwapTotal - SwapFree`).
    pub swap_used: u64,
}

/// Parses page cache and swap from `/proc/meminfo` (missing fields count as 0).
#[must_use]
pub fn parse_meminfo_extra(meminfo: &str) -> MemoryExtra {
    let field = |name: &str| {
        meminfo
            .lines()
            .find_map(|line| {
                let rest = line.strip_prefix(name)?.strip_prefix(':')?;
                let kib: u64 = rest.split_whitespace().next()?.parse().ok()?;
                Some(kib.saturating_mul(1_024))
            })
            .unwrap_or(0)
    };
    let swap_total = field("SwapTotal");
    MemoryExtra {
        cached: field("Cached").saturating_add(field("Buffers")),
        swap_total,
        swap_used: swap_total.saturating_sub(field("SwapFree")),
    }
}

/// Parses the `running/total` scheduling entities of `/proc/loadavg` (the
/// fourth field): `(running, total)` processes and threads.
#[must_use]
pub fn parse_loadavg_tasks(loadavg: &str) -> Option<(u64, u64)> {
    let (running, total) = loadavg.split_whitespace().nth(3)?.split_once('/')?;
    Some((running.parse().ok()?, total.parse().ok()?))
}

/// Parses `/proc/sys/fs/file-nr` into the number of open file handles
/// (allocated minus free).
#[must_use]
pub fn parse_file_nr(file_nr: &str) -> Option<u64> {
    let mut fields = file_nr.split_whitespace().map(str::parse::<u64>);
    let allocated = fields.next()?.ok()?;
    let free = fields.next()?.ok()?;
    Some(allocated.saturating_sub(free))
}

/// Bytes read and written since boot, summed over whole physical disks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DiskIo {
    /// Bytes read.
    pub read_bytes: u64,
    /// Bytes written.
    pub written_bytes: u64,
}

/// `true` for a device whose I/O is already counted on another one (a
/// partition, device-mapper or RAID volume) or that is not a disk (loop, RAM,
/// optical, floppy).
fn skip_block_device(name: &str) -> bool {
    if ["loop", "ram", "zram", "dm-", "md", "sr", "fd", "nbd"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
    {
        return true;
    }
    let digits_end = name.trim_end_matches(|c: char| c.is_ascii_digit());
    let has_digits = digits_end.len() < name.len();
    // nvme0n1p2, mmcblk0p1: a `p<digits>` suffix after a device with digits.
    if (name.starts_with("nvme") || name.starts_with("mmcblk")) && has_digits {
        return digits_end.ends_with('p');
    }
    // sda1, vdb2, xvda1, hda3: a trailing number after the letters.
    ["sd", "vd", "xvd", "hd"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
        && has_digits
}

/// Parses `/proc/diskstats` (sectors are always 512 bytes there), summing
/// whole physical disks only. Malformed lines are ignored.
#[must_use]
pub fn parse_diskstats(diskstats: &str) -> DiskIo {
    diskstats
        .lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let name = *fields.get(2)?;
            if skip_block_device(name) {
                return None;
            }
            let sectors_read: u64 = fields.get(5)?.parse().ok()?;
            let sectors_written: u64 = fields.get(9)?.parse().ok()?;
            Some((sectors_read, sectors_written))
        })
        .fold(DiskIo::default(), |acc, (read, written)| DiskIo {
            read_bytes: acc.read_bytes.saturating_add(read.saturating_mul(512)),
            written_bytes: acc
                .written_bytes
                .saturating_add(written.saturating_mul(512)),
        })
}

/// Parses the three load averages of `/proc/loadavg`.
#[must_use]
pub fn parse_loadavg(loadavg: &str) -> Option<[f64; 3]> {
    let mut fields = loadavg.split_whitespace().map(str::parse::<f64>);
    Some([
        fields.next()?.ok()?,
        fields.next()?.ok()?,
        fields.next()?.ok()?,
    ])
}

/// Received and sent bytes summed over physical interfaces.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct NetTotals {
    /// Bytes received.
    pub rx_bytes: u64,
    /// Bytes sent.
    pub tx_bytes: u64,
}

/// `true` for virtual interfaces whose traffic is already counted elsewhere.
fn is_virtual(interface: &str) -> bool {
    interface == "lo"
        || ["veth", "docker", "br-", "virbr", "cni", "flannel", "vxlan"]
            .iter()
            .any(|prefix| interface.starts_with(prefix))
}

/// Parses `/proc/net/dev` per physical interface, skipping loopback and
/// virtual interfaces, sorted by name. Malformed lines are ignored.
#[must_use]
pub fn parse_net_dev_interfaces(net_dev: &str) -> Vec<(String, NetTotals)> {
    let mut interfaces: Vec<(String, NetTotals)> = net_dev
        .lines()
        .filter_map(|line| {
            let (name, counters) = line.split_once(':')?;
            let name = name.trim();
            if is_virtual(name) {
                return None;
            }
            let counters: Vec<u64> = counters
                .split_whitespace()
                .map(str::parse)
                .collect::<Result<_, _>>()
                .ok()?;
            // Receive: bytes packets errs drop fifo frame compressed multicast;
            // transmit: bytes ...
            Some((
                name.to_owned(),
                NetTotals {
                    rx_bytes: *counters.first()?,
                    tx_bytes: *counters.get(8)?,
                },
            ))
        })
        .collect();
    interfaces.sort_by(|a, b| a.0.cmp(&b.0));
    interfaces
}

/// Parses `/proc/net/dev`, summing physical interfaces only (see
/// [`parse_net_dev_interfaces`]).
#[must_use]
pub fn parse_net_dev(net_dev: &str) -> NetTotals {
    parse_net_dev_interfaces(net_dev)
        .into_iter()
        .fold(NetTotals::default(), |acc, (_, n)| NetTotals {
            rx_bytes: acc.rx_bytes.saturating_add(n.rx_bytes),
            tx_bytes: acc.tx_bytes.saturating_add(n.tx_bytes),
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const STAT: &str = "\
cpu  4705 356 584 3699 23 23 0 0 0 0
cpu0 1393280 32966 572056 13343292 6130 0 17875 0 23933 0
intr 114930548 113199788 3 0 5 263 0 4 [... lots more numbers ...]
ctxt 1990473
btime 1062191376
";

    const MEMINFO: &str = "\
MemTotal:       16303428 kB
MemFree:          917284 kB
MemAvailable:   10295152 kB
Buffers:          402468 kB
Cached:          8662620 kB
SwapCached:            0 kB
";

    const NET_DEV: &str = "\
Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo: 2776770   11307    0    0    0     0          0         0  2776770   11307    0    0    0     0       0          0
  eth0: 1215645    2751    0    0    0     0          0         0  1782404    4324    0    0    0   427       0          0
 wlan0: 100 1 0 0 0 0 0 0 200 2 0 0 0 0 0 0
docker0: 999 1 0 0 0 0 0 0 999 1 0 0 0 0 0 0
vethab12cd: 555 1 0 0 0 0 0 0 555 1 0 0 0 0 0 0
br-5f2e1a: 777 1 0 0 0 0 0 0 777 1 0 0 0 0 0 0
garbage line
";

    #[test]
    fn parses_the_aggregate_cpu_line() {
        let cpu = parse_cpu(STAT).unwrap();
        assert_eq!(cpu.idle, 3_699 + 23);
        assert_eq!(cpu.total, 4_705 + 356 + 584 + 3_699 + 23 + 23);
        assert_eq!(cpu.user, 4_705 + 356);
        assert_eq!(cpu.system, 584 + 23);
        assert_eq!(cpu.iowait, 23);
        assert_eq!(cpu.steal, 0);
        assert_eq!(parse_cpu("intr 1 2 3\n"), None);
        assert_eq!(parse_cpu("cpu 1 x 3 4\n"), None);
        assert_eq!(parse_cpu("cpu 1 2\n"), None);
    }

    #[test]
    fn cpu_percent_is_the_busy_share_of_the_delta() {
        let a = CpuTimes {
            idle: 100,
            total: 200,
            ..CpuTimes::default()
        };
        let b = CpuTimes {
            idle: 175,
            total: 300,
            ..CpuTimes::default()
        };
        assert!((cpu_percent(a, b) - 25.0).abs() < 1e-9);
        assert!(cpu_percent(b, b).abs() < f64::EPSILON);
        // Counter wrap or reset never produces nonsense.
        assert!(cpu_percent(b, a).abs() < f64::EPSILON);
    }

    #[test]
    fn cpu_modes_are_shares_of_the_delta() {
        let a = parse_cpu("cpu 100 0 50 800 10 0 0 0 0 0\n").unwrap();
        let b = parse_cpu("cpu 140 10 60 830 30 5 5 20 0 0\n").unwrap();
        // Delta: user 50, system 20, idle 30, iowait 20, steal 20 = 140 ticks.
        let modes = cpu_modes(a, b);
        assert!((modes.user - 50.0 / 1.4).abs() < 1e-9);
        assert!((modes.system - 20.0 / 1.4).abs() < 1e-9);
        assert!((modes.iowait - 20.0 / 1.4).abs() < 1e-9);
        assert!((modes.steal - 20.0 / 1.4).abs() < 1e-9);
        assert_eq!(cpu_modes(b, b), CpuModes::default());
        assert_eq!(
            cpu_modes(b, a),
            CpuModes::default(),
            "a reset is never negative"
        );
    }

    #[test]
    fn parses_cache_and_swap() {
        let meminfo =
            format!("{MEMINFO}SwapTotal:       2097148 kB\nSwapFree:        1048574 kB\n");
        assert_eq!(
            parse_meminfo_extra(&meminfo),
            MemoryExtra {
                cached: (8_662_620 + 402_468) * 1_024,
                swap_total: 2_097_148 * 1_024,
                swap_used: 1_048_574 * 1_024,
            }
        );
        assert_eq!(parse_meminfo_extra(""), MemoryExtra::default());
    }

    #[test]
    fn parses_tasks_and_file_handles() {
        assert_eq!(
            parse_loadavg_tasks("0.20 0.18 0.12 3/812 11206\n"),
            Some((3, 812))
        );
        assert_eq!(parse_loadavg_tasks("0.20 0.18 0.12\n"), None);
        assert_eq!(parse_file_nr("4128\t0\t9223372036854775807\n"), Some(4128));
        assert_eq!(parse_file_nr("10 4 100"), Some(6));
        assert_eq!(parse_file_nr("x"), None);
    }

    const DISKSTATS: &str = "\
   7       0 loop0 61 0 2176 15 0 0 0 0 0 40 15 0 0 0 0 0 0
   8       0 sda 9000 100 200000 3000 5000 300 400000 9000 0 8000 12000 0 0 0 0 0 0
   8       1 sda1 8000 100 190000 2900 4900 300 390000 8800 0 7900 11700 0 0 0 0 0 0
 259       0 nvme0n1 100 0 1000 10 50 0 3000 20 0 30 30 0 0 0 0 0 0
 259       1 nvme0n1p1 90 0 900 9 40 0 2000 18 0 25 27 0 0 0 0 0 0
 253       0 dm-0 50 0 500 5 20 0 800 9 0 9 14 0 0 0 0 0 0
 179       0 mmcblk0 10 0 20 1 1 0 2 1 0 1 2 0 0 0 0 0 0
 179       1 mmcblk0p1 10 0 20 1 1 0 2 1 0 1 2 0 0 0 0 0 0
 202       0 xvda 5 0 8 1 1 0 16 1 0 1 2
 202       1 xvda1 5 0 8 1 1 0 16 1 0 1 2
broken
";

    #[test]
    fn sums_whole_disks_only() {
        assert_eq!(
            parse_diskstats(DISKSTATS),
            DiskIo {
                read_bytes: (200_000 + 1_000 + 20 + 8) * 512,
                written_bytes: (400_000 + 3_000 + 2 + 16) * 512,
            }
        );
        assert_eq!(parse_diskstats(""), DiskIo::default());
    }

    #[test]
    fn lists_physical_interfaces() {
        let interfaces = parse_net_dev_interfaces(NET_DEV);
        let names: Vec<&str> = interfaces.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["eth0", "wlan0"]);
        assert_eq!(
            interfaces[1].1,
            NetTotals {
                rx_bytes: 100,
                tx_bytes: 200
            }
        );
    }

    #[test]
    fn parses_meminfo_with_and_without_mem_available() {
        assert_eq!(
            parse_meminfo(MEMINFO),
            Some((16_303_428 * 1_024, 10_295_152 * 1_024))
        );
        let old = "MemTotal: 1000 kB\nMemFree: 100 kB\nBuffers: 50 kB\nCached: 200 kB\n";
        assert_eq!(parse_meminfo(old), Some((1_024_000, 350 * 1_024)));
        assert_eq!(parse_meminfo("MemFree: 1 kB\n"), None);
        // MemTotalX must not match MemTotal.
        assert_eq!(parse_meminfo("MemTotalX: 5 kB\n"), None);
    }

    #[test]
    fn parses_loadavg() {
        assert_eq!(
            parse_loadavg("0.20 0.18 0.12 1/80 11206\n"),
            Some([0.20, 0.18, 0.12])
        );
        assert_eq!(parse_loadavg("0.20 x"), None);
    }

    #[test]
    fn sums_physical_interfaces_only() {
        assert_eq!(
            parse_net_dev(NET_DEV),
            NetTotals {
                rx_bytes: 1_215_645 + 100,
                tx_bytes: 1_782_404 + 200,
            }
        );
        assert_eq!(parse_net_dev(""), NetTotals::default());
    }
}
