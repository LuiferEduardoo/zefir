//! The production [`HostProbe`]: Docker (`DockerDiscovery`), `/proc`
//! (`ProcHost`), the file system and `nginx -T`. Read-only.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;
use std::path::Path;

use async_trait::async_trait;
use zefir_adapters::discovery::{ContainerNginx, DockerDiscovery, HostNginx, ProcHost, load};
use zefir_domain::Hostname;
use zefir_domain::migration::{NginxConfig, NginxHost};
use zefir_domain::ports::{ContainerDiscovery, HostInspector};

use super::facts::{HostFacts, HostProbe};
use super::paths;

/// Reads this host.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemProbe;

/// Free bytes in the file system holding `path` or its nearest existing
/// parent.
fn free_disk(path: &Path) -> Option<u64> {
    let existing = path.ancestors().find(|p| p.exists())?;
    let stat = rustix::fs::statvfs(existing).ok()?;
    Some(stat.f_bavail.saturating_mul(stat.f_frsize))
}

/// Returns `true` when `/etc/passwd` has the user.
fn user_exists(name: &str) -> bool {
    std::fs::read_to_string("/etc/passwd")
        .is_ok_and(|passwd| passwd.lines().any(|l| l.split(':').next() == Some(name)))
}

#[async_trait]
impl HostProbe for SystemProbe {
    async fn gather(&self, data_dir: &Path) -> HostFacts {
        let docker = match DockerDiscovery::connect_local() {
            Ok(discovery) => discovery
                .unmanaged_containers()
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        let proc = ProcHost::new();
        let listeners = proc.listeners().await.unwrap_or_default();
        let addresses = proc.addresses().await.unwrap_or_default();
        let existing: BTreeSet<_> = paths::watched(data_dir)
            .into_iter()
            .filter(|p| p.exists())
            .collect();
        let units: BTreeMap<_, _> = paths::unit_files()
            .into_iter()
            .filter_map(|p| std::fs::read_to_string(&p).ok().map(|c| (p, c)))
            .collect();
        HostFacts {
            arch: std::env::consts::ARCH.to_owned(),
            is_root: rustix::process::geteuid().is_root(),
            systemd: Path::new("/run/systemd/system").is_dir(),
            docker,
            listeners,
            addresses,
            host_nginx: HostNginx::find().is_some(),
            free_disk: free_disk(data_dir),
            existing,
            units,
            user_exists: user_exists(paths::SERVICE_USER),
        }
    }

    async fn resolve(&self, domain: &Hostname) -> Result<Vec<IpAddr>, String> {
        let addresses = tokio::net::lookup_host((domain.as_str(), 443))
            .await
            .map_err(|e| e.to_string())?;
        let mut unique: Vec<IpAddr> = Vec::new();
        for address in addresses.map(|a| a.ip()) {
            if !unique.contains(&address) {
                unique.push(address);
            }
        }
        Ok(unique)
    }

    async fn nginx_config(&self, nginx: &NginxHost) -> Result<NginxConfig, String> {
        match nginx {
            NginxHost::Host => {
                let source = HostNginx::find().ok_or("nginx is not on the PATH anymore")?;
                load(&source).await.map_err(|e| e.to_string())
            }
            NginxHost::Container(name) => {
                let source =
                    ContainerNginx::connect_local(name.clone()).map_err(|e| e.to_string())?;
                load(&source).await.map_err(|e| e.to_string())
            }
        }
    }
}
