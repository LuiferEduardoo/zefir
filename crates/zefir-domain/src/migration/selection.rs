//! What the operator chose to migrate, and where nginx runs (pure).
//!
//! The installer (`zefir install`) finds nginx with [`find_nginx_container`]
//! (or on the host), plans with the [`super::Planner`], lets the operator pick
//! candidates, and hands the resulting [`MigrationSelection`] to a
//! [`crate::ports::MigrationExecutor`].

use std::collections::BTreeSet;
use std::fmt;
use std::num::NonZeroU16;

use thiserror::Error;

use super::container::DiscoveredContainer;
use super::nginx::NginxListen;
use super::planner::{Candidate, MigrationPlan, SitePlan};
use crate::ImageRef;

/// The loopback port nginx keeps serving the sites that are not migrated on
/// (decision 6 of plan 0002), unless the operator picks another one.
pub const DEFAULT_NGINX_PORT: u16 = 8080;

/// Repository basenames treated as nginx: the official image (`nginx`,
/// `library/nginx`, `docker.io/library/nginx`, mirrors such as
/// `ghcr.io/acme/nginx`), the unprivileged variant and `OpenResty`. Images that
/// generate their configuration themselves (`nginx-proxy`,
/// `nginx-proxy-manager`) are not: their sites live elsewhere.
const NGINX_IMAGES: &[&str] = &["nginx", "nginx-unprivileged", "openresty"];

/// Returns `true` when `image` (as written in the container's configuration)
/// is an nginx image: its repository's last path component is `nginx`,
/// `nginx-unprivileged` or `openresty`, whatever the registry, namespace, tag
/// or digest.
#[must_use]
pub fn is_nginx_image(image: &str) -> bool {
    let Ok(image) = ImageRef::new(image.trim()) else {
        return false;
    };
    let repository = image.repository().to_ascii_lowercase();
    let basename = repository.rsplit('/').next().unwrap_or_default();
    NGINX_IMAGES.contains(&basename)
}

/// The container nginx runs in, among `containers`: one with an nginx image
/// ([`is_nginx_image`]), preferring a running one that publishes host port 80
/// or 443, then any running one, then the first one.
#[must_use]
pub fn find_nginx_container(containers: &[DiscoveredContainer]) -> Option<&DiscoveredContainer> {
    let nginx: Vec<&DiscoveredContainer> = containers
        .iter()
        .filter(|c| is_nginx_image(&c.image))
        .collect();
    let serves_web = |c: &&&DiscoveredContainer| {
        c.running
            && c.ports
                .iter()
                .any(|p| matches!(p.host_port, Some(80 | 443)))
    };
    nginx
        .iter()
        .find(serves_web)
        .or_else(|| nginx.iter().find(|c| c.running))
        .or_else(|| nginx.first())
        .copied()
}

/// Where the nginx that serves the sites runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NginxHost {
    /// On the host (`nginx` on the `PATH`, configuration under `/etc/nginx`).
    Host,
    /// In the container with this name.
    Container(String),
}

impl fmt::Display for NginxHost {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host => f.write_str("the host"),
            Self::Container(name) => write!(f, "container `{name}`"),
        }
    }
}

/// A selection the executor cannot accept.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum SelectionError {
    /// An index is not a candidate of the plan.
    #[error("candidate {0} is not in the plan")]
    UnknownCandidate(usize),
    /// The candidate is [`super::Classification::Unsupported`].
    #[error("`{0}` cannot be migrated (unsupported)")]
    Unsupported(String),
    /// nginx cannot be moved to this loopback port.
    #[error("invalid nginx port {0}: Caddy takes ports 80 and 443")]
    InvalidNginxPort(u16),
}

/// The confirmed choice of the operator: a [`MigrationPlan`], the candidates to
/// migrate (never an unsupported one), where nginx runs, and the loopback port
/// the sites that stay in nginx move to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationSelection {
    plan: MigrationPlan,
    selected: Vec<usize>,
    nginx: Option<NginxHost>,
    nginx_port: NonZeroU16,
}

impl MigrationSelection {
    /// Validates a selection: every index is a candidate of `plan` that is
    /// importable, and `nginx_port` is neither 80 nor 443. Indices are sorted
    /// and deduplicated.
    ///
    /// # Errors
    ///
    /// Returns the first [`SelectionError`].
    pub fn new(
        plan: MigrationPlan,
        selected: impl IntoIterator<Item = usize>,
        nginx: Option<NginxHost>,
        nginx_port: NonZeroU16,
    ) -> Result<Self, SelectionError> {
        if matches!(nginx_port.get(), 80 | 443) {
            return Err(SelectionError::InvalidNginxPort(nginx_port.get()));
        }
        let selected: BTreeSet<usize> = selected.into_iter().collect();
        for &index in &selected {
            let candidate = plan
                .candidates
                .get(index)
                .ok_or(SelectionError::UnknownCandidate(index))?;
            if !candidate.is_importable() {
                return Err(SelectionError::Unsupported(
                    candidate.container_name.clone(),
                ));
            }
        }
        Ok(Self {
            plan,
            selected: selected.into_iter().collect(),
            nginx,
            nginx_port,
        })
    }

    /// The whole plan (every candidate and site, selected or not).
    #[must_use]
    pub fn plan(&self) -> &MigrationPlan {
        &self.plan
    }

    /// Indices into [`MigrationPlan::candidates`] of the selected candidates,
    /// sorted.
    #[must_use]
    pub fn selected(&self) -> &[usize] {
        &self.selected
    }

    /// The selected candidates, in plan order.
    pub fn candidates(&self) -> impl Iterator<Item = &Candidate> {
        self.selected.iter().map(|&i| &self.plan.candidates[i])
    }

    /// Returns `true` when nothing is selected.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.selected.is_empty()
    }

    /// Where nginx runs; `None` when no nginx was found (containers are
    /// migrated without domains).
    #[must_use]
    pub fn nginx(&self) -> Option<&NginxHost> {
        self.nginx.as_ref()
    }

    /// The loopback port nginx serves the sites it keeps on.
    #[must_use]
    pub fn nginx_port(&self) -> NonZeroU16 {
        self.nginx_port
    }

    /// The `listen` an earlier Zefir migration moved nginx's kept sites to,
    /// when there was one: Caddy already holds ports 80/443 and the hand-over
    /// is not repeated (see [`MigrationPlan::handed_over_listen`]).
    #[must_use]
    pub fn handed_over_listen(&self) -> Option<&NginxListen> {
        self.plan.handed_over_listen()
    }

    /// The nginx sites that stay in nginx (behind Caddy, on the loopback
    /// port).
    pub fn kept_sites(&self) -> impl Iterator<Item = &SitePlan> {
        self.plan.kept_sites(&self.selected)
    }

    /// The nginx sites that move to Caddy with the selected candidates.
    pub fn moved_sites(&self) -> impl Iterator<Item = &SitePlan> {
        self.plan
            .sites
            .iter()
            .filter(|s| s.candidates.iter().any(|c| self.selected.contains(c)))
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;
    use crate::migration::{
        DiscoveredEnv, DiscoveredPort, DiscoveredRestart, NetworkMode, Planner,
    };
    use crate::ports::PortProtocol;

    fn container(
        name: &str,
        image: &str,
        running: bool,
        host_port: Option<u16>,
    ) -> DiscoveredContainer {
        DiscoveredContainer {
            id: format!("{name}-id"),
            name: name.to_owned(),
            image: image.to_owned(),
            image_in_registry: Some(true),
            running,
            env: DiscoveredEnv::new(),
            ports: host_port
                .map(|port| DiscoveredPort {
                    container_port: NonZeroU16::new(80).unwrap(),
                    protocol: PortProtocol::Tcp,
                    host_ip: None,
                    host_port: Some(port),
                })
                .into_iter()
                .collect(),
            mounts: Vec::new(),
            networks: Vec::new(),
            network_mode: NetworkMode::Bridge,
            privileged: false,
            restart: DiscoveredRestart::No,
            command: None,
            entrypoint: None,
            extra_settings: Vec::new(),
            labels: std::collections::BTreeMap::new(),
        }
    }

    #[test]
    fn recognizes_nginx_images() {
        for image in [
            "nginx",
            "nginx:1.27-alpine",
            "library/nginx",
            "docker.io/library/nginx:stable",
            "ghcr.io/acme/nginx@sha256:0123abcd",
            "registry.local:5000/nginx:1",
            "nginxinc/nginx-unprivileged:1.27",
            "openresty/openresty:alpine",
            "NGINX:latest",
        ] {
            assert!(is_nginx_image(image), "{image}");
        }
        for image in [
            "nginxproxy/nginx-proxy",
            "jc21/nginx-proxy-manager",
            "my-nginx-app",
            "nginx-exporter",
            "caddy:2",
            "",
            "nginx :1",
            "registry:5000/",
        ] {
            assert!(!is_nginx_image(image), "{image}");
        }
    }

    #[test]
    fn prefers_the_nginx_container_serving_the_web_ports() {
        let containers = vec![
            container("app", "nginx-exporter", true, Some(80)),
            container("old", "nginx:1.25", false, Some(80)),
            container("side", "nginx:1.27", true, None),
            container("edge", "nginx:1.27", true, Some(443)),
        ];
        assert_eq!(find_nginx_container(&containers).unwrap().name, "edge");
        assert_eq!(find_nginx_container(&containers[..3]).unwrap().name, "side");
        assert_eq!(find_nginx_container(&containers[..2]).unwrap().name, "old");
        assert!(find_nginx_container(&containers[..1]).is_none());
        assert!(find_nginx_container(&[]).is_none());
    }

    fn plan() -> MigrationPlan {
        let mut privileged = container("root", "busybox:1", true, None);
        privileged.privileged = true;
        Planner::new().plan(
            &[
                container("api", "acme/api:1", true, None),
                privileged,
                container("web", "acme/web:1", true, None),
            ],
            None,
        )
    }

    #[test]
    fn a_selection_is_sorted_deduplicated_and_importable() {
        let port = NonZeroU16::new(DEFAULT_NGINX_PORT).unwrap();
        let selection =
            MigrationSelection::new(plan(), [2, 0, 2], Some(NginxHost::Host), port).unwrap();
        assert_eq!(selection.selected(), &[0, 2]);
        let names: Vec<&str> = selection
            .candidates()
            .map(|c| c.container_name.as_str())
            .collect();
        assert_eq!(names, ["api", "web"]);
        assert!(!selection.is_empty());
        assert_eq!(selection.nginx(), Some(&NginxHost::Host));
        assert_eq!(selection.nginx_port(), port);
        assert_eq!(selection.kept_sites().count(), 0);
        assert_eq!(selection.moved_sites().count(), 0);

        let none = MigrationSelection::new(plan(), [], None, port).unwrap();
        assert!(none.is_empty());
    }

    #[test]
    fn rejects_unknown_unsupported_and_web_ports() {
        let port = NonZeroU16::new(DEFAULT_NGINX_PORT).unwrap();
        assert_eq!(
            MigrationSelection::new(plan(), [7], None, port),
            Err(SelectionError::UnknownCandidate(7))
        );
        assert_eq!(
            MigrationSelection::new(plan(), [0, 1], None, port),
            Err(SelectionError::Unsupported("root".to_owned()))
        );
        for web in [80, 443] {
            assert_eq!(
                MigrationSelection::new(plan(), [0], None, NonZeroU16::new(web).unwrap()),
                Err(SelectionError::InvalidNginxPort(web))
            );
        }
    }

    #[test]
    fn locations_display() {
        assert_eq!(NginxHost::Host.to_string(), "the host");
        assert_eq!(
            NginxHost::Container("edge".into()).to_string(),
            "container `edge`"
        );
    }
}
