//! Pulls from a private registry: a `zefir-test-` `registry:2` container with
//! htpasswd authentication on a random `127.0.0.1` port (Docker trusts
//! loopback registries over plain HTTP).
//!
//! Run with `cargo test -p zefir-adapters --test docker_registry -- --ignored`.
#![cfg(feature = "docker")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::IpAddr;
use std::num::NonZeroU16;
use std::time::Duration;

use bollard::auth::DockerCredentials;
use bollard::query_parameters::{
    InspectContainerOptions, PushImageOptions, RemoveImageOptions, TagImageOptions,
};
use futures_util::TryStreamExt as _;
use zefir_adapters::test_support::{TestScope, WHOAMI};
use zefir_domain::ports::{
    BindMount, ContainerRuntime, ContainerSpec, Labels, NetworkAttachment, NetworkSpec,
    PortProtocol, PublishedPort, RestartPolicy,
};
use zefir_domain::{EnvKey, EnvVars, ImageRef, RegistryAuth, RegistryHost, SecretValue};

const REGISTRY_IMAGE: &str = "registry:2";
const USER: &str = "zefir-test";
const PASSWORD: &str = "zefir-test-password";
/// `htpasswd -Bbn zefir-test zefir-test-password` (the registry only accepts
/// bcrypt).
const HTPASSWD: &str = "zefir-test:$2y$05$wt5M1qZcQ8SeayuycixonulkLuh8rQPOi.xyGMPmnZxU51BU90nAm\n";

/// Starts the registry and returns its `127.0.0.1:<port>` address.
async fn start_registry(scope: &TestScope, auth_dir: &std::path::Path) -> String {
    scope.ensure_image(REGISTRY_IMAGE).await;
    let network = scope.name("net");
    scope
        .runtime
        .ensure_network(&NetworkSpec {
            name: network.clone(),
            internal: false,
            labels: Labels::new(),
        })
        .await
        .unwrap();
    let mut env = EnvVars::new();
    for (key, value) in [
        ("REGISTRY_AUTH", "htpasswd"),
        ("REGISTRY_AUTH_HTPASSWD_REALM", "zefir-test"),
        ("REGISTRY_AUTH_HTPASSWD_PATH", "/auth/htpasswd"),
    ] {
        env.insert(EnvKey::new(key).unwrap(), value);
    }
    let name = scope.name("registry");
    let spec = ContainerSpec {
        name: name.clone(),
        image: ImageRef::new(REGISTRY_IMAGE).unwrap(),
        cmd: None,
        env,
        labels: Labels::new(),
        networks: vec![NetworkAttachment {
            network,
            aliases: vec![],
        }],
        published_ports: vec![PublishedPort {
            host_ip: IpAddr::from([127, 0, 0, 1]),
            host_port: 0,
            container_port: NonZeroU16::new(5000).unwrap(),
            protocol: PortProtocol::Tcp,
        }],
        mounts: vec![BindMount {
            source: auth_dir.to_owned(),
            target: "/auth".to_owned(),
            read_only: true,
        }],
        volumes: vec![],
        restart_policy: RestartPolicy::No,
        stop_grace: Duration::from_secs(1),
        memory_limit_bytes: Some(256 * 1024 * 1024),
    };
    scope.runtime.create_container(&spec).await.unwrap();
    scope.runtime.start_container(&name).await.unwrap();
    let port = scope
        .docker
        .inspect_container(&name, None::<InspectContainerOptions>)
        .await
        .unwrap()
        .network_settings
        .and_then(|n| n.ports)
        .and_then(|ports| ports.get("5000/tcp").cloned().flatten())
        .and_then(|bindings| bindings.first()?.host_port.clone())
        .expect("registry port published");
    let address = format!("127.0.0.1:{port}");

    // Ready once it answers (401: authentication is required).
    let client = reqwest::Client::new();
    for _ in 0..100 {
        let status = client
            .get(format!("http://{address}/v2/"))
            .send()
            .await
            .map(|r| r.status().as_u16());
        if status.is_ok_and(|s| s == 401) {
            return address;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the test registry did not come up at {address}");
}

fn auth(address: &str, password: &str) -> RegistryAuth {
    RegistryAuth {
        host: RegistryHost::new(address).unwrap(),
        username: USER.to_owned(),
        password: SecretValue::new(password),
    }
}

#[tokio::test]
#[ignore = "needs a Docker daemon (and pulls registry:2)"]
async fn private_images_pull_only_with_their_credential() {
    TestScope::new()
        .run(async |scope| {
            let auth_dir = tempfile::tempdir().unwrap();
            std::fs::write(auth_dir.path().join("htpasswd"), HTPASSWD).unwrap();
            let address = start_registry(scope, auth_dir.path()).await;

            // Push a small image under `<registry>/<prefix>/whoami:1`.
            scope.ensure_image(WHOAMI).await;
            let repo = format!("{address}/{}/whoami", scope.prefix);
            scope
                .docker
                .tag_image(
                    WHOAMI,
                    Some(TagImageOptions {
                        repo: Some(repo.clone()),
                        tag: Some("1".to_owned()),
                    }),
                )
                .await
                .unwrap();
            scope
                .docker
                .push_image(
                    &repo,
                    Some(PushImageOptions {
                        tag: Some("1".to_owned()),
                        ..Default::default()
                    }),
                    Some(DockerCredentials {
                        username: Some(USER.to_owned()),
                        password: Some(PASSWORD.to_owned()),
                        serveraddress: Some(address.clone()),
                        ..Default::default()
                    }),
                )
                .try_collect::<Vec<_>>()
                .await
                .unwrap();
            let image = ImageRef::new(format!("{repo}:1")).unwrap();
            assert_eq!(
                image.registry_host(),
                Some(RegistryHost::new(&address).unwrap())
            );
            // Forget the local tag: the next pull must come from the registry.
            scope
                .docker
                .remove_image(image.as_str(), None::<RemoveImageOptions>, None)
                .await
                .unwrap();
            assert!(!scope.runtime.image_exists(&image).await.unwrap());

            let anonymous = scope.runtime.pull_image(&image, None).await.unwrap_err();
            assert!(
                anonymous.to_string().to_lowercase().contains("auth"),
                "{anonymous}"
            );
            let wrong = scope
                .runtime
                .pull_image(&image, Some(&auth(&address, "wrong-password")))
                .await
                .unwrap_err();
            assert!(!wrong.to_string().contains("wrong-password"), "{wrong}");
            assert!(!scope.runtime.image_exists(&image).await.unwrap());

            scope
                .runtime
                .pull_image(&image, Some(&auth(&address, PASSWORD)))
                .await
                .unwrap();
            assert!(scope.runtime.image_exists(&image).await.unwrap());
        })
        .await;
}
