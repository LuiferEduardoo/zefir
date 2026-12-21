//! Helpers shared by the Docker-backed integration tests.
//!
//! Every resource is named `zefir-test-<random>-*` and labeled `dev.zefir.test=true`
//! (plus a per-run label), and [`TestScope::cleanup`] removes exactly those resources.
#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;

use bollard::Docker;
use bollard::query_parameters::{
    ListContainersOptions, ListImagesOptions, ListNetworksOptions, RemoveContainerOptions,
    RemoveImageOptions,
};
use futures_util::FutureExt;
use zefir_adapters::docker::DockerRuntime;
use zefir_domain::naming::{ResourceNaming, labels};
use zefir_domain::ports::Labels;

/// Label carrying the unique id of one test run.
pub const RUN_LABEL: &str = "dev.zefir.test.run";

/// Image used for service containers in tests.
pub const WHOAMI: &str = "traefik/whoami:v1.10";

pub struct TestScope {
    /// Unique prefix, `zefir-test-<6 hex>`.
    pub prefix: String,
    pub naming: ResourceNaming,
    pub runtime: DockerRuntime,
    pub docker: Docker,
}

impl TestScope {
    pub fn new() -> Self {
        let id = zefir_domain::ProjectId::generate()
            .as_uuid()
            .simple()
            .to_string();
        let prefix = format!("zefir-test-{}", &id[id.len() - 6..]);
        let docker = Docker::connect_with_local_defaults().expect("docker client");
        let runtime =
            DockerRuntime::new(docker.clone()).with_scope_labels(self::scope_labels(&prefix));
        Self {
            naming: ResourceNaming::new(prefix.clone()).unwrap(),
            prefix,
            runtime,
            docker,
        }
    }

    /// Labels identifying this run's resources (also stamped by the runtime).
    pub fn labels(&self) -> Labels {
        scope_labels(&self.prefix)
    }

    pub fn name(&self, suffix: &str) -> String {
        format!("{}-{suffix}", self.prefix)
    }

    /// Runs `body`, then removes this run's resources even if `body` panicked.
    pub async fn run(self, body: impl AsyncFnOnce(&Self)) {
        let outcome = AssertUnwindSafe(body(&self)).catch_unwind().await;
        self.cleanup().await;
        if let Err(panic) = outcome {
            std::panic::resume_unwind(panic);
        }
    }

    /// Removes containers, networks and images carrying this run's label.
    pub async fn cleanup(&self) {
        let filters = HashMap::from([(
            "label".to_owned(),
            vec![
                format!("{}=true", labels::TEST),
                format!("{RUN_LABEL}={}", self.prefix),
            ],
        )]);
        let containers = self
            .docker
            .list_containers(Some(ListContainersOptions {
                all: true,
                filters: Some(filters.clone()),
                ..Default::default()
            }))
            .await
            .unwrap_or_default();
        for id in containers.into_iter().filter_map(|c| c.id) {
            let _ = self
                .docker
                .remove_container(
                    &id,
                    Some(RemoveContainerOptions {
                        force: true,
                        ..Default::default()
                    }),
                )
                .await;
        }
        let networks = self
            .docker
            .list_networks(Some(ListNetworksOptions {
                filters: Some(filters.clone()),
            }))
            .await
            .unwrap_or_default();
        for name in networks.into_iter().filter_map(|n| n.name) {
            assert!(
                name.starts_with(&self.prefix),
                "refusing to remove network {name}"
            );
            let _ = self.docker.remove_network(&name).await;
        }
        let images = self
            .docker
            .list_images(Some(ListImagesOptions {
                filters: Some(filters),
                ..Default::default()
            }))
            .await
            .unwrap_or_default();
        for image in images {
            let _ = self
                .docker
                .remove_image(
                    &image.id,
                    Some(RemoveImageOptions {
                        force: true,
                        ..Default::default()
                    }),
                    None,
                )
                .await;
        }
    }
}

pub fn scope_labels(prefix: &str) -> Labels {
    Labels::from([
        (labels::TEST.to_owned(), "true".to_owned()),
        (RUN_LABEL.to_owned(), prefix.to_owned()),
    ])
}
