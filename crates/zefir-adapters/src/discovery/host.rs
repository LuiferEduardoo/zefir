//! [`HostInspector`] over `/proc`: the host's addresses (`/proc/net/fib_trie`,
//! `/proc/net/if_inet6`) and its listening TCP sockets (`/proc/net/tcp`,
//! `/proc/net/tcp6`, owners from `/proc/<pid>/fd` and `/proc/<pid>/comm`).
//! Read-only.

use std::collections::{BTreeSet, HashMap};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use zefir_domain::ports::{DiscoveryError, HostInspector, HostListener};

/// The `st` value of a socket in the `LISTEN` state.
const TCP_LISTEN: &str = "0A";
/// The `scope` value of a global IPv6 address in `if_inet6`.
const SCOPE_GLOBAL: &str = "00";

/// Reads the host's network facts from a `/proc` file system.
#[derive(Debug, Clone)]
pub struct ProcHost {
    root: PathBuf,
}

impl Default for ProcHost {
    fn default() -> Self {
        Self::new()
    }
}

impl ProcHost {
    /// Reads `/proc`.
    #[must_use]
    pub fn new() -> Self {
        Self::with_root("/proc")
    }

    /// Reads a `/proc`-shaped directory at `root` (tests).
    #[must_use]
    pub fn with_root(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    fn read(&self, relative: &str) -> Result<Option<String>, DiscoveryError> {
        let path = self.root.join(relative);
        match std::fs::read_to_string(&path) {
            Ok(text) => Ok(Some(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(DiscoveryError::Unavailable(format!(
                "cannot read {}: {e}",
                path.display()
            ))),
        }
    }

    fn addresses_blocking(&self) -> Result<Vec<IpAddr>, DiscoveryError> {
        let mut addresses: Vec<IpAddr> = Vec::new();
        if let Some(text) = self.read("net/fib_trie")? {
            addresses.extend(parse_fib_trie(&text).into_iter().map(IpAddr::V4));
        }
        if let Some(text) = self.read("net/if_inet6")? {
            addresses.extend(parse_if_inet6(&text).into_iter().map(IpAddr::V6));
        }
        let mut seen = BTreeSet::new();
        addresses.retain(|a| !a.is_loopback() && !a.is_unspecified() && seen.insert(*a));
        Ok(addresses)
    }

    fn listeners_blocking(&self) -> Result<Vec<HostListener>, DiscoveryError> {
        let mut sockets = Vec::new();
        for file in ["net/tcp", "net/tcp6"] {
            if let Some(text) = self.read(file)? {
                sockets.extend(parse_tcp_listeners(&text));
            }
        }
        let owners = socket_owners(&self.root);
        let mut listeners: Vec<HostListener> = sockets
            .into_iter()
            .map(|s| HostListener {
                address: s.address,
                port: s.port,
                process: owners.get(&s.inode).cloned(),
            })
            .collect();
        listeners.sort_by_key(|l| (l.port, l.address));
        listeners.dedup();
        Ok(listeners)
    }
}

#[async_trait]
impl HostInspector for ProcHost {
    async fn addresses(&self) -> Result<Vec<IpAddr>, DiscoveryError> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.addresses_blocking())
            .await
            .map_err(|e| DiscoveryError::Unavailable(e.to_string()))?
    }

    async fn listeners(&self) -> Result<Vec<HostListener>, DiscoveryError> {
        let this = self.clone();
        tokio::task::spawn_blocking(move || this.listeners_blocking())
            .await
            .map_err(|e| DiscoveryError::Unavailable(e.to_string()))?
    }
}

/// The local IPv4 addresses of `/proc/net/fib_trie`: every `|-- <address>`
/// entry followed by a `/32 host LOCAL` line, without duplicates (the file
/// lists the `Main` and `Local` tables).
#[must_use]
pub fn parse_fib_trie(text: &str) -> Vec<Ipv4Addr> {
    let mut current = None;
    let mut addresses = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(address) = line.strip_prefix("|--") {
            current = address.trim().parse::<Ipv4Addr>().ok();
        } else if line.starts_with("/32 host LOCAL") {
            if let Some(address) = current.take()
                && !addresses.contains(&address)
            {
                addresses.push(address);
            }
        } else if !line.starts_with('/') {
            current = None;
        }
    }
    addresses
}

/// The global IPv6 addresses of `/proc/net/if_inet6` (one per line: 32 hex
/// digits, interface index, prefix length, scope, flags, name); link-local and
/// host-scoped ones are skipped.
#[must_use]
pub fn parse_if_inet6(text: &str) -> Vec<Ipv6Addr> {
    text.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 4 || fields[3] != SCOPE_GLOBAL {
                return None;
            }
            u128::from_str_radix(fields[0], 16)
                .ok()
                .filter(|_| fields[0].len() == 32)
                .map(Ipv6Addr::from)
        })
        .collect()
}

/// A listening socket of `/proc/net/tcp{,6}`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpSocket {
    /// Local address.
    pub address: IpAddr,
    /// Local port.
    pub port: u16,
    /// The socket's inode (matches `socket:[<inode>]` in `/proc/<pid>/fd`).
    pub inode: u64,
}

/// The sockets in the `LISTEN` state of `/proc/net/tcp` or `/proc/net/tcp6`.
/// Addresses are hexadecimal in host byte order (little endian on the
/// supported targets), 32 bits at a time; ports are big-endian hexadecimal.
#[must_use]
pub fn parse_tcp_listeners(text: &str) -> Vec<TcpSocket> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            if fields.len() < 10 || fields[3] != TCP_LISTEN {
                return None;
            }
            let (address, port) = fields[1].split_once(':')?;
            Some(TcpSocket {
                address: parse_hex_address(address)?,
                port: u16::from_str_radix(port, 16).ok()?,
                inode: fields[9].parse().ok()?,
            })
        })
        .collect()
}

fn parse_hex_address(hex: &str) -> Option<IpAddr> {
    // Each 32-bit word is the in-memory (network order) bytes read as a
    // little-endian integer.
    let word = |i: usize| {
        hex.get(i * 8..i * 8 + 8)
            .and_then(|w| u32::from_str_radix(w, 16).ok())
            .map(u32::to_le_bytes)
    };
    match hex.len() {
        8 => Some(IpAddr::V4(Ipv4Addr::from(word(0)?))),
        32 => {
            let mut bytes = [0_u8; 16];
            for i in 0..4 {
                bytes[i * 4..i * 4 + 4].copy_from_slice(&word(i)?);
            }
            Some(IpAddr::V6(Ipv6Addr::from(bytes)))
        }
        _ => None,
    }
}

/// Maps socket inodes to the name (`comm`) of a process holding them. Processes
/// that vanish or cannot be read (another user's, without root) are skipped.
fn socket_owners(root: &Path) -> HashMap<u64, String> {
    let mut owners = HashMap::new();
    let Ok(entries) = std::fs::read_dir(root) else {
        return owners;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }
        let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        let mut comm = None;
        for fd in fds.flatten() {
            let Ok(target) = std::fs::read_link(fd.path()) else {
                continue;
            };
            let Some(inode) = target
                .to_str()
                .and_then(|t| t.strip_prefix("socket:["))
                .and_then(|t| t.strip_suffix(']'))
                .and_then(|t| t.parse::<u64>().ok())
            else {
                continue;
            };
            if comm.is_none() {
                comm = std::fs::read_to_string(entry.path().join("comm"))
                    .ok()
                    .map(|c| c.trim().to_owned());
            }
            if let Some(comm) = &comm {
                owners.entry(inode).or_insert_with(|| comm.clone());
            }
        }
    }
    owners
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const FIB_TRIE: &str = "\
Main:
  +-- 0.0.0.0/0 3 0 4
     |-- 0.0.0.0
        /0 universe UNICAST
     |-- 10.0.0.5
        /32 host LOCAL
        /32 link BROADCAST
     +-- 127.0.0.0/8 2 0 2
        +-- 127.0.0.0/31 1 0 0
           |-- 127.0.0.0
              /8 host LOCAL
           |-- 127.0.0.1
              /32 host LOCAL
        |-- 127.255.255.255
           /32 link BROADCAST
     |-- 172.17.0.1
        /32 host LOCAL
Local:
  +-- 0.0.0.0/0 3 0 4
     |-- 10.0.0.5
        /32 host LOCAL
     |-- 10.0.0.255
        /32 link BROADCAST
";

    #[test]
    fn reads_local_ipv4_addresses() {
        let addresses = parse_fib_trie(FIB_TRIE);
        let expected: Vec<Ipv4Addr> = ["10.0.0.5", "127.0.0.1", "172.17.0.1"]
            .iter()
            .map(|a| a.parse().unwrap())
            .collect();
        assert_eq!(addresses, expected);
        assert_eq!(parse_fib_trie(""), Vec::<Ipv4Addr>::new());
    }

    #[test]
    fn reads_global_ipv6_addresses() {
        let text = "\
20010db8000000000000000000000010 02 40 00 80     eth0
fe8000000000000002155dfffe96f21c 02 40 20 80     eth0
00000000000000000000000000000001 01 80 10 80       lo
nothex 02 40 00 80 eth1
";
        assert_eq!(
            parse_if_inet6(text),
            ["2001:db8::10".parse::<Ipv6Addr>().unwrap()]
        );
    }

    #[test]
    fn reads_listening_sockets() {
        let v4 = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:20FB 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 4242 1 0 100 0 0 10 0
   1: 00000000:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 77 1 0 100 0 0 10 0
   2: 0500000A:D3A2 0100000A:01BB 01 00000000:00000000 00:00000000 00000000  1000        0 99 1 0 20 4 30 10 -1
";
        let sockets = parse_tcp_listeners(v4);
        assert_eq!(
            sockets,
            [
                TcpSocket {
                    address: "127.0.0.1".parse().unwrap(),
                    port: 8443,
                    inode: 4242
                },
                TcpSocket {
                    address: "0.0.0.0".parse().unwrap(),
                    port: 80,
                    inode: 77
                },
            ]
        );
        let v6 = "\
  sl  local_address                         remote_address                        st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 00000000000000000000000000000000:01BB 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 88 1 0 100 0 0 10 0
   1: 00000000000000000000000001000000:20FC 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 89 1 0 100 0 0 10 0
   2: B80D0120000000000000000010000000:0050 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 90 1 0 100 0 0 10 0
";
        let sockets = parse_tcp_listeners(v6);
        let addresses: Vec<(IpAddr, u16)> = sockets.iter().map(|s| (s.address, s.port)).collect();
        assert_eq!(
            addresses,
            [
                ("::".parse().unwrap(), 443),
                ("::1".parse().unwrap(), 8444),
                ("2001:db8::10".parse().unwrap(), 80),
            ]
        );
    }

    #[tokio::test]
    async fn inspects_a_proc_tree() {
        let root = tempfile::tempdir().unwrap();
        let net = root.path().join("net");
        std::fs::create_dir_all(&net).unwrap();
        std::fs::write(net.join("fib_trie"), FIB_TRIE).unwrap();
        std::fs::write(
            net.join("tcp"),
            "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
             0: 00000000:0050 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 77 1 0 100 0 0 10 0\n\
             1: 0100007F:20FB 00000000:0000 0A 00000000:00000000 00:00000000 00000000     0        0 78 1 0 100 0 0 10 0\n",
        )
        .unwrap();
        // Process 12 (nginx) holds socket 77; process 13 cannot be read.
        let fd = root.path().join("12/fd");
        std::fs::create_dir_all(&fd).unwrap();
        std::os::unix::fs::symlink("socket:[77]", fd.join("6")).unwrap();
        std::os::unix::fs::symlink("/dev/null", fd.join("0")).unwrap();
        std::fs::write(root.path().join("12/comm"), "nginx\n").unwrap();
        std::fs::create_dir_all(root.path().join("13")).unwrap();
        std::fs::create_dir_all(root.path().join("self")).unwrap();

        let host = ProcHost::with_root(root.path());
        let addresses = host.addresses().await.unwrap();
        assert_eq!(
            addresses,
            [
                "10.0.0.5".parse::<IpAddr>().unwrap(),
                "172.17.0.1".parse().unwrap()
            ]
        );
        let listeners = host.listeners().await.unwrap();
        assert_eq!(
            listeners,
            [
                HostListener {
                    address: "0.0.0.0".parse().unwrap(),
                    port: 80,
                    process: Some("nginx".into())
                },
                HostListener {
                    address: "127.0.0.1".parse().unwrap(),
                    port: 8443,
                    process: None
                },
            ]
        );

        let empty = tempfile::tempdir().unwrap();
        let host = ProcHost::with_root(empty.path());
        assert_eq!(host.addresses().await.unwrap(), Vec::<IpAddr>::new());
        assert_eq!(host.listeners().await.unwrap(), Vec::new());
    }
}
