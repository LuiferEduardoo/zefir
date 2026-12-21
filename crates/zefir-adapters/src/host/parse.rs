//! Pure parsers for `/proc` files, tested against fixtures.

/// Aggregate CPU time counters from `/proc/stat`, in clock ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuTimes {
    /// Ticks spent idle (`idle + iowait`).
    pub idle: u64,
    /// All ticks (`user + nice + system + idle + iowait + irq + softirq + steal`).
    pub total: u64,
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
    let idle = fields[3].saturating_add(fields.get(4).copied().unwrap_or(0));
    Some(CpuTimes {
        idle,
        total: counted.iter().fold(0u64, |a, b| a.saturating_add(*b)),
    })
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

/// Parses `/proc/net/dev`, skipping loopback and virtual interfaces. Malformed
/// lines are ignored.
#[must_use]
pub fn parse_net_dev(net_dev: &str) -> NetTotals {
    net_dev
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
            Some((*counters.first()?, *counters.get(8)?))
        })
        .fold(NetTotals::default(), |acc, (rx, tx)| NetTotals {
            rx_bytes: acc.rx_bytes.saturating_add(rx),
            tx_bytes: acc.tx_bytes.saturating_add(tx),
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
        assert_eq!(parse_cpu("intr 1 2 3\n"), None);
        assert_eq!(parse_cpu("cpu 1 x 3 4\n"), None);
        assert_eq!(parse_cpu("cpu 1 2\n"), None);
    }

    #[test]
    fn cpu_percent_is_the_busy_share_of_the_delta() {
        let a = CpuTimes {
            idle: 100,
            total: 200,
        };
        let b = CpuTimes {
            idle: 175,
            total: 300,
        };
        assert!((cpu_percent(a, b) - 25.0).abs() < 1e-9);
        assert!(cpu_percent(b, b).abs() < f64::EPSILON);
        // Counter wrap or reset never produces nonsense.
        assert!(cpu_percent(b, a).abs() < f64::EPSILON);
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
