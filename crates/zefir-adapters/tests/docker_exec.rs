//! Integration tests for `ContainerExec` against a real Docker daemon.
//!
//! Run with `cargo test -p zefir-adapters -- --ignored`.
#![cfg(feature = "docker")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use futures_util::{StreamExt as _, TryStreamExt as _, stream};
use zefir_adapters::test_support::TestScope;
use zefir_domain::ports::{
    ByteStream, ContainerExec as _, ContainerRuntime as _, ContainerSpec, EXEC_STDERR_TAIL_BYTES,
    ExecEvent, ExecSpec, Labels, NetworkAttachment, NetworkSpec, RestartPolicy, RuntimeError,
    StoreError,
};
use zefir_domain::{EnvVars, ImageRef, SecretValue};

const BUSYBOX: &str = "busybox:latest";

async fn container(scope: &TestScope) -> String {
    let image = ImageRef::new(BUSYBOX).unwrap();
    if !scope.runtime.image_exists(&image).await.unwrap() {
        scope.runtime.pull_image(&image, None).await.unwrap();
    }
    let network = scope.name("net");
    scope
        .runtime
        .ensure_network(&NetworkSpec {
            name: network.clone(),
            internal: true,
            labels: Labels::new(),
        })
        .await
        .unwrap();
    let name = scope.name("exec");
    scope
        .runtime
        .create_container(&ContainerSpec {
            name: name.clone(),
            image,
            cmd: Some(vec!["sleep".into(), "300".into()]),
            env: EnvVars::new(),
            labels: Labels::new(),
            networks: vec![NetworkAttachment {
                network,
                aliases: vec![],
            }],
            published_ports: vec![],
            mounts: vec![],
            volumes: vec![],
            restart_policy: RestartPolicy::No,
            stop_grace: Duration::from_secs(1),
            memory_limit_bytes: Some(64 * 1024 * 1024),
        })
        .await
        .unwrap();
    name
}

fn sh(script: &str) -> ExecSpec {
    ExecSpec {
        argv: vec!["sh".into(), "-c".into(), script.into()],
        env: vec![],
    }
}

/// Runs a script to its end: its output, exit code and errors.
async fn run(
    scope: &TestScope,
    name: &str,
    spec: ExecSpec,
    stdin: Option<ByteStream>,
) -> Result<(Vec<u8>, i64, String), RuntimeError> {
    let events: Vec<ExecEvent> = scope
        .runtime
        .exec(name, spec, stdin)
        .await?
        .try_collect()
        .await?;
    let mut out = Vec::new();
    let mut end = None;
    for event in events {
        assert!(end.is_none(), "the end is the last event");
        match event {
            ExecEvent::Stdout(bytes) => out.extend(bytes),
            ExecEvent::Exited { code, stderr } => end = Some((code, stderr)),
        }
    }
    let (code, stderr) = end.unwrap();
    Ok((out, code, stderr))
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn exec_streams_binary_data_both_ways() {
    TestScope::new()
        .run(async |scope| {
            let name = container(scope).await;
            let err = run(scope, &name, sh("true"), None).await.unwrap_err();
            assert!(matches!(err, RuntimeError::Conflict(_)), "{err:?}");
            scope.runtime.start_container(&name).await.unwrap();

            // Every byte value, 8 MiB, through `cat` and back.
            let data: Vec<u8> = (0..8 * 1024 * 1024_u32)
                .map(|i| (i.wrapping_mul(2_654_435_761) >> 24).to_le_bytes()[0])
                .collect();
            let chunks: Vec<Result<Vec<u8>, StoreError>> =
                data.chunks(100_000).map(|c| Ok(c.to_vec())).collect();
            let stdin = stream::iter(chunks).boxed();
            let (out, code, stderr) = run(scope, &name, sh("cat"), Some(stdin)).await.unwrap();
            assert_eq!((code, stderr.as_str()), (0, ""));
            assert!(out == data, "the bytes changed");

            // The environment, the exit code and the tail of stderr.
            let spec = ExecSpec {
                env: vec![("TOKEN".into(), SecretValue::new("a \"b\" $c\nd"))],
                ..sh("printf %s \"$TOKEN\"; seq 1 5000 >&2; exit 3")
            };
            let (out, code, stderr) = run(scope, &name, spec, None).await.unwrap();
            assert_eq!(out, b"a \"b\" $c\nd");
            assert_eq!(code, 3);
            assert_eq!(stderr.len(), EXEC_STDERR_TAIL_BYTES);
            assert!(stderr.ends_with("5000\n"));

            let spec = ExecSpec {
                argv: vec!["no-such-program".into()],
                env: vec![],
            };
            match run(scope, &name, spec, None).await {
                Ok((_, code, _)) => assert!(code == 126 || code == 127, "{code}"),
                Err(err) => assert!(err.to_string().contains("no-such-program"), "{err}"),
            }
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn exec_never_passes_off_partial_input_as_success() {
    TestScope::new()
        .run(async |scope| {
            let name = container(scope).await;
            scope.runtime.start_container(&name).await.unwrap();

            // The source of the input fails.
            let stdin = stream::iter([
                Ok(b"half".to_vec()),
                Err(StoreError::Io("disk gone".into())),
            ])
            .boxed();
            let err = run(scope, &name, sh("cat"), Some(stdin)).await.unwrap_err();
            assert!(err.to_string().contains("disk gone"), "{err}");

            // The program succeeds without reading it all.
            let stdin = stream::repeat_with(|| Ok(vec![0_u8; 65_536]))
                .take(1_000)
                .boxed();
            let err = run(scope, &name, sh("head -c 1 > /dev/null"), Some(stdin))
                .await
                .unwrap_err();
            assert!(err.to_string().contains("without reading"), "{err}");

            // The container dies meanwhile.
            let output = scope.runtime.exec(&name, sh("echo a; sleep 60"), None);
            let mut output = output.await.unwrap();
            assert_eq!(
                output.next().await.unwrap().unwrap(),
                ExecEvent::Stdout(b"a\n".to_vec())
            );
            scope.runtime.remove_container(&name, true).await.unwrap();
            let end = output.next().await.unwrap();
            assert!(
                !matches!(end, Ok(ExecEvent::Exited { code: 0, .. })),
                "{end:?}"
            );
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn exec_refuses_containers_that_are_not_managed() {
    TestScope::new()
        .run(async |scope| {
            let name = container(scope).await;
            scope.runtime.start_container(&name).await.unwrap();
            // Another scope does not own it.
            let other = TestScope::new();
            let err = other.runtime.exec(&name, sh("id"), None).await.err();
            assert!(matches!(err, Some(RuntimeError::NotManaged(_))), "{err:?}");
        })
        .await;
}
