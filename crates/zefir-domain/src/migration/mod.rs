//! Migration of an existing Docker + nginx host (milestone M6e), pure.
//!
//! The installer discovers, read-only, the containers Zefir does not manage
//! ([`DiscoveredContainer`], through the [`crate::ports::ContainerDiscovery`]
//! port) and the sites nginx serves ([`NginxConfig`], parsed from `nginx -T`
//! obtained through [`crate::ports::NginxConfigSource`]). The [`Planner`] turns
//! both into a [`MigrationPlan`]:
//!
//! - **Matching.** A site goes with a container when its `proxy_pass`
//!   (directly or through an `upstream`) targets the container's address or DNS
//!   name on one of its networks, or a port it publishes on the host (loopback
//!   when nginx runs on the host, or one of the host's addresses).
//! - **Candidates.** Each container becomes a [`Candidate`]: its Compose project
//!   (or [`IMPORTED_PROJECT`]) and service name, image, exposure (the proxied
//!   container port), domains (`server_name`s), environment (credentials marked
//!   by [`looks_like_secret`]), volumes (reused in place) and a [`Cutover`]
//!   (stop-first for databases with read-write data).
//! - **Classification.** [`Classification::Ready`] when one `location /`
//!   proxies to it and nothing else needs a decision;
//!   [`Classification::NeedsReview`] with the exact directives Caddy will not
//!   replicate (other locations, rewrites, `auth_basic`, custom headers,
//!   WebSocket headers, static files, several upstream servers, …) and the
//!   settings that change; [`Classification::Unsupported`] (never migrated)
//!   without an image reference, with `network_mode: host`, privileged, or with
//!   a bind mount the [`crate::BindPolicy`] refuses.
//! - **Sites.** Every `server` block is a [`SitePlan`] with its [`SiteKind`]:
//!   redirect-only blocks go with the candidates whose domains they redirect,
//!   and [`SitePlan::findings_if_kept`] tells what to review in a site that
//!   stays in nginx behind Caddy (`$scheme`/`$https`, decision 6 of plan 0002).
//! - **Selection.** The operator's choice is a [`MigrationSelection`]
//!   (importable candidates only, where nginx runs — see
//!   [`find_nginx_container`] — and the loopback port nginx keeps its other
//!   sites on), which a [`crate::ports::MigrationExecutor`] carries out.

mod container;
mod nginx;
mod planner;
mod secrets;
mod selection;

#[cfg(test)]
mod tests;

pub use container::{
    COMPOSE_PROJECT_LABEL, COMPOSE_SERVICE_LABEL, DiscoveredContainer, DiscoveredEnv,
    DiscoveredMount, DiscoveredNetwork, DiscoveredPort, DiscoveredRestart, MountSource,
    NetworkMode,
};
pub use nginx::{
    NginxConfig, NginxDirective, NginxListen, NginxLocation, NginxSite, NginxUpstream, ProxyPass,
    ProxyTarget, split_host_port,
};
pub(crate) use planner::slugify;
pub use planner::{
    Candidate, Classification, Cutover, Finding, IMPORTED_PROJECT, ImportedEnv, MigrationPlan,
    Planner, SiteKind, SitePlan,
};
pub use secrets::looks_like_secret;
pub use selection::{
    DEFAULT_NGINX_PORT, MigrationSelection, NginxHost, SelectionError, find_nginx_container,
    is_nginx_image,
};
