//! Service volumes with `DockerRuntime`: named volumes, bind mounts and the bind
//! policy.
//!
//! The Docker test is `#[ignore]`d: run it with
//! `cargo test -p zefir-adapters --test docker_volumes -- --ignored`. It only
//! creates `zefir-test-*` resources labeled `dev.zefir.test=true`, and removes
//! them (the test volume included) when it ends.
#![cfg(feature = "docker")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use zefir_adapters::docker::DockerRuntime;
use zefir_adapters::test_support::{CADDY, TestScope};
use zefir_domain::naming::labels;
use zefir_domain::ports::{
    ContainerRuntime, ContainerSpec, Labels, NetworkAttachment, NetworkSpec, RestartPolicy,
    RuntimeError,
};
use zefir_domain::{EnvVars, ImageRef, Volume};

fn volume(source: &str, target: &str, read_only: bool) -> Volume {
    Volume {
        source: source.parse().unwrap(),
        target: target.parse().unwrap(),
        read_only,
    }
}

/// A shell container (the Caddy image is Alpine-based) running `script`.
fn shell(name: &str, network: &str, script: &str, volumes: Vec<Volume>) -> ContainerSpec {
    ContainerSpec {
        name: name.to_owned(),
        image: ImageRef::new(CADDY).unwrap(),
        cmd: Some(vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()]),
        env: EnvVars::new(),
        labels: Labels::new(),
        networks: vec![NetworkAttachment {
            network: network.to_owned(),
            aliases: vec![],
        }],
        published_ports: vec![],
        mounts: vec![],
        volumes,
        restart_policy: RestartPolicy::No,
        stop_grace: Duration::from_secs(1),
        memory_limit_bytes: None,
    }
}

#[tokio::test]
async fn refused_bind_mounts_fail_before_reaching_docker() {
    // No daemon is contacted: the policy is checked before any Docker call.
    let runtime = DockerRuntime::connect_local().unwrap();
    let spec = |source: &str| {
        shell(
            "zefir-test-policy",
            "zefir-test-none",
            "true",
            vec![volume(source, "/host", true)],
        )
    };
    for source in ["/var/run/docker.sock", "/run/zefir", "/"] {
        let err = runtime.create_container(&spec(source)).await.unwrap_err();
        assert!(matches!(err, RuntimeError::Invalid(_)), "{source}: {err:?}");
    }

    // A symlink to a denied path is checked where it points.
    let dir = tempfile::tempdir().unwrap();
    let link = dir.path().join("proc");
    std::os::unix::fs::symlink("/proc", &link).unwrap();
    let err = runtime
        .create_container(&spec(link.to_str().unwrap()))
        .await
        .unwrap_err();
    assert!(matches!(err, RuntimeError::Invalid(_)), "{err:?}");

    // Nodes may deny more paths.
    let runtime = runtime.with_bind_policy(
        zefir_domain::BindPolicy::standard().deny(dir.path().to_str().unwrap().parse().unwrap()),
    );
    let err = runtime
        .create_container(&spec(dir.path().to_str().unwrap()))
        .await
        .unwrap_err();
    assert!(matches!(err, RuntimeError::Invalid(_)), "{err:?}");
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn containers_mount_named_volumes_and_read_only_bind_mounts() {
    TestScope::new()
        .run(async |scope| {
            scope.ensure_image(CADDY).await;
            let rt = &scope.runtime;
            let net = scope.name("net");
            rt.ensure_network(&NetworkSpec {
                name: net.clone(),
                internal: false,
                labels: Labels::new(),
            })
            .await
            .unwrap();

            let host = tempfile::tempdir().unwrap();
            std::fs::write(host.path().join("hello"), "from the host").unwrap();
            let host_dir = host.path().to_str().unwrap().to_owned();
            let data = scope.name("data");

            // The named volume is created; the bind mount is read-only.
            let writer = scope.name("writer");
            let script = "cat /host/hello > /data/copied && \
                          if touch /host/denied 2>/dev/null; then exit 3; fi";
            rt.create_container(&shell(
                &writer,
                &net,
                script,
                vec![
                    volume(&data, "/data", false),
                    volume(&host_dir, "/host", true),
                ],
            ))
            .await
            .unwrap();
            rt.start_container(&writer).await.unwrap();
            assert_eq!(rt.wait_container(&writer).await.unwrap(), 0);
            assert!(
                !host.path().join("denied").exists(),
                "the read-only bind mount was written"
            );

            let created = scope.docker.inspect_volume(&data).await.unwrap();
            let volume_labels = created.labels;
            assert_eq!(
                volume_labels.get(labels::MANAGED).map(String::as_str),
                Some("true")
            );
            assert_eq!(
                volume_labels.get(labels::TEST).map(String::as_str),
                Some("true")
            );

            // An existing volume is reused in place, with its data; removing
            // the containers never removes it.
            let reader = scope.name("reader");
            rt.create_container(&shell(
                &reader,
                &net,
                "test \"$(cat /data/copied)\" = 'from the host'",
                vec![volume(&data, "/data", true)],
            ))
            .await
            .unwrap();
            rt.start_container(&reader).await.unwrap();
            assert_eq!(rt.wait_container(&reader).await.unwrap(), 0);
            rt.remove_container(&writer, true).await.unwrap();
            rt.remove_container(&reader, true).await.unwrap();
            assert!(scope.docker.inspect_volume(&data).await.is_ok());

            // A missing bind source is not created.
            let missing = host.path().join("missing");
            let err = rt
                .create_container(&shell(
                    &scope.name("missing"),
                    &net,
                    "true",
                    vec![volume(missing.to_str().unwrap(), "/host", false)],
                ))
                .await
                .unwrap_err();
            assert!(!missing.exists(), "{err:?}");
            assert!(
                rt.inspect_container(&scope.name("missing"))
                    .await
                    .unwrap()
                    .is_none()
            );
        })
        .await;
}
