//! Integration tests for the runtime calls blue-green deploys rely on: exit codes,
//! image digests, image removal, container addresses and readiness probes.
//!
//! Run with `cargo test -p zefir-adapters -- --ignored`.
#![cfg(all(feature = "docker", feature = "probe"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::num::NonZeroU16;
use std::time::Duration;

use zefir_adapters::probe::NetworkProber;
use zefir_adapters::test_support::{CADDY, TestScope, WHOAMI};
use zefir_domain::ports::{
    ContainerRuntime, ContainerSpec, Labels, NetworkAttachment, NetworkSpec, ProbeTarget, Prober,
    RestartPolicy, RuntimeError,
};
use zefir_domain::{EnvVars, ImageRef, ProbeSpec};

fn spec(name: &str, image: &ImageRef, network: &str, cmd: Option<&[&str]>) -> ContainerSpec {
    ContainerSpec {
        name: name.to_owned(),
        image: image.clone(),
        cmd: cmd.map(|c| c.iter().map(|s| (*s).to_owned()).collect()),
        env: EnvVars::new(),
        labels: Labels::new(),
        networks: vec![NetworkAttachment {
            network: network.to_owned(),
            aliases: vec![],
        }],
        published_ports: vec![],
        mounts: vec![],
        volumes: vec![],
        restart_policy: RestartPolicy::No,
        stop_grace: Duration::from_secs(1),
        memory_limit_bytes: None,
    }
}

async fn network(scope: &TestScope) -> String {
    let name = scope.name("net");
    scope
        .runtime
        .ensure_network(&NetworkSpec {
            name: name.clone(),
            internal: false,
            labels: Labels::new(),
        })
        .await
        .unwrap();
    name
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn wait_reports_exit_codes() {
    TestScope::new()
        .run(async |scope| {
            scope.ensure_image(CADDY).await;
            let rt = &scope.runtime;
            let net = network(scope).await;
            let caddy = ImageRef::new(CADDY).unwrap();
            for (suffix, cmd, code) in [
                ("ok", ["caddy", "version"], 0),
                ("fail", ["caddy", "no-such-command"], 1),
            ] {
                let name = scope.name(suffix);
                rt.create_container(&spec(&name, &caddy, &net, Some(&cmd)))
                    .await
                    .unwrap();
                rt.start_container(&name).await.unwrap();
                assert_eq!(rt.wait_container(&name).await.unwrap(), code, "{cmd:?}");
                // Waiting on a stopped container returns immediately.
                assert_eq!(rt.wait_container(&name).await.unwrap(), code);
            }
            let err = rt.wait_container(&scope.name("missing")).await.unwrap_err();
            assert!(matches!(err, RuntimeError::NotFound(_)), "{err:?}");
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn image_digests_and_removal() {
    TestScope::new()
        .run(async |scope| {
            let rt = &scope.runtime;
            scope.ensure_image(WHOAMI).await;
            let whoami = ImageRef::new(WHOAMI).unwrap();
            let digest = rt.image_digest(&whoami).await.unwrap().unwrap();
            assert!(digest.has_digest());
            assert_eq!(digest.repository(), "traefik/whoami");

            // A local-only tag has no registry digest with the classic image store.
            // The containerd image store (Docker's default since 29) lists a content
            // digest under every name, so it resolves to the local repository instead.
            let local = scope.tag_image(WHOAMI, "app", "v1").await;
            if let Some(local_digest) = rt.image_digest(&local).await.unwrap() {
                assert!(local_digest.has_digest());
                assert_eq!(local_digest.repository(), local.repository());
            }

            // Removing an extra tag only untags: the image and its containers stay.
            let net = network(scope).await;
            let name = scope.name("user");
            rt.create_container(&spec(&name, &local, &net, None))
                .await
                .unwrap();
            assert!(rt.remove_image(&local).await.unwrap());
            assert!(rt.inspect_container(&name).await.unwrap().is_some());
            assert!(!rt.remove_image(&local).await.unwrap());
            // The source image is untouched.
            assert!(rt.image_exists(&whoami).await.unwrap());
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn running_containers_are_probed_by_address() {
    TestScope::new()
        .run(async |scope| {
            let rt = &scope.runtime;
            scope.ensure_image(WHOAMI).await;
            let net = network(scope).await;
            let name = scope.name("probe");
            let whoami = ImageRef::new(WHOAMI).unwrap();
            rt.create_container(&spec(&name, &whoami, &net, None))
                .await
                .unwrap();
            rt.start_container(&name).await.unwrap();
            let info = rt.inspect_container(&name).await.unwrap().unwrap();
            let address = *info.addresses.get(&net).expect("address on the network");

            let prober = NetworkProber::new().unwrap();
            let target = |port| ProbeTarget {
                address,
                port: NonZeroU16::new(port).unwrap(),
            };
            let http = ProbeSpec {
                timeout: Duration::from_secs(1),
                ..ProbeSpec::http("/health").unwrap()
            };
            let mut healthy = false;
            for _ in 0..50 {
                if prober.probe(target(80), &http).await.is_healthy() {
                    healthy = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(healthy, "whoami never became healthy");
            assert!(
                prober
                    .probe(target(80), &ProbeSpec::tcp())
                    .await
                    .is_healthy()
            );
            let closed = ProbeSpec {
                timeout: Duration::from_millis(500),
                ..ProbeSpec::tcp()
            };
            assert!(!prober.probe(target(81), &closed).await.is_healthy());
        })
        .await;
}
