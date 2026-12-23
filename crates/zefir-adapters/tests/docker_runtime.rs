//! Integration tests for `DockerRuntime` against a real Docker daemon.
//!
//! Run with `cargo test -p zefir-adapters -- --ignored`.
#![cfg(feature = "docker")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::time::Duration;

use bollard::models::{ContainerConfig, ContainerCreateBody, NetworkCreateRequest};
use bollard::query_parameters::{
    CommitContainerOptions, CreateContainerOptions, InspectNetworkOptions,
};
use futures_util::{StreamExt, TryStreamExt};
use zefir_adapters::test_support::{self as common, TestScope, WHOAMI};
use zefir_domain::naming::labels;
use zefir_domain::ports::{
    ContainerEventKind, ContainerRuntime, ContainerSpec, ContainerState, ImagePruneFilter, Labels,
    LogOptions, NetworkAttachment, NetworkSpec, RestartPolicy, RuntimeError,
};
use zefir_domain::{EnvKey, EnvVars, ImageRef};

fn network(name: &str, internal: bool) -> NetworkSpec {
    NetworkSpec {
        name: name.to_owned(),
        internal,
        labels: Labels::new(),
    }
}

fn whoami_spec(name: &str, networks: &[(&str, &[&str])]) -> ContainerSpec {
    let mut env = EnvVars::new();
    env.insert(EnvKey::new("WHOAMI_NAME").unwrap(), name);
    ContainerSpec {
        name: name.to_owned(),
        image: ImageRef::new(WHOAMI).unwrap(),
        cmd: None,
        env,
        labels: Labels::from([(labels::SERVICE.to_owned(), "whoami".to_owned())]),
        networks: networks
            .iter()
            .map(|(network, aliases)| NetworkAttachment {
                network: (*network).to_owned(),
                aliases: aliases.iter().map(|a| (*a).to_owned()).collect(),
            })
            .collect(),
        published_ports: vec![],
        mounts: vec![],
        volumes: vec![],
        restart_policy: RestartPolicy::No,
        stop_grace: Duration::from_secs(2),
        memory_limit_bytes: Some(64 * 1024 * 1024),
    }
}

async fn ensure_whoami(scope: &TestScope) {
    let image = ImageRef::new(WHOAMI).unwrap();
    if !scope.runtime.image_exists(&image).await.unwrap() {
        scope.runtime.pull_image(&image, None).await.unwrap();
    }
    assert!(scope.runtime.image_exists(&image).await.unwrap());
}

/// Creates a container through the raw Docker API that is labeled as a test resource
/// but NOT as managed by Zefir.
async fn create_unmanaged_container(scope: &TestScope, name: &str) {
    let mut labels: HashMap<_, _> = scope.labels().into_iter().collect();
    labels.remove(labels::MANAGED);
    scope
        .docker
        .create_container(
            Some(CreateContainerOptions {
                name: Some(name.to_owned()),
                ..Default::default()
            }),
            ContainerCreateBody {
                image: Some(WHOAMI.to_owned()),
                labels: Some(labels),
                ..Default::default()
            },
        )
        .await
        .unwrap();
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn networks_are_idempotent_and_ownership_is_enforced() {
    TestScope::new()
        .run(async |scope| {
            let rt = &scope.runtime;
            let edge = scope.name("edge");
            let private = scope.name("p-shop");

            rt.ensure_network(&network(&edge, false)).await.unwrap();
            rt.ensure_network(&network(&edge, false)).await.unwrap();
            rt.ensure_network(&network(&private, true)).await.unwrap();

            let inspected = scope
                .docker
                .inspect_network(&private, None::<InspectNetworkOptions>)
                .await
                .unwrap();
            assert_eq!(inspected.internal, Some(true));
            let net_labels = inspected.labels.unwrap();
            assert_eq!(
                net_labels.get(labels::MANAGED).map(String::as_str),
                Some("true")
            );
            assert_eq!(
                net_labels.get(labels::TEST).map(String::as_str),
                Some("true")
            );

            let err = rt
                .ensure_network(&network(&private, false))
                .await
                .unwrap_err();
            assert!(matches!(err, RuntimeError::Conflict(_)), "{err:?}");

            // A network we did not create (no managed label) is never touched.
            let foreign = scope.name("foreign");
            let mut foreign_labels: HashMap<_, _> = scope.labels().into_iter().collect();
            foreign_labels.remove(labels::MANAGED);
            scope
                .docker
                .create_network(NetworkCreateRequest {
                    name: foreign.clone(),
                    labels: Some(foreign_labels),
                    ..Default::default()
                })
                .await
                .unwrap();
            let err = rt
                .ensure_network(&network(&foreign, false))
                .await
                .unwrap_err();
            assert!(matches!(err, RuntimeError::NotManaged(_)), "{err:?}");
            let err = rt.remove_network(&foreign).await.unwrap_err();
            assert!(matches!(err, RuntimeError::NotManaged(_)), "{err:?}");

            rt.remove_network(&private).await.unwrap();
            rt.remove_network(&private).await.unwrap();
            assert!(
                scope
                    .docker
                    .inspect_network(&private, None::<InspectNetworkOptions>)
                    .await
                    .is_err()
            );
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn container_lifecycle() {
    TestScope::new()
        .run(async |scope| {
            let rt = &scope.runtime;
            ensure_whoami(scope).await;
            let (edge, private) = (scope.name("edge"), scope.name("p-shop"));
            rt.ensure_network(&network(&edge, false)).await.unwrap();
            rt.ensure_network(&network(&private, false)).await.unwrap();

            let name = scope.name("shop--api");
            let spec = whoami_spec(&name, &[(&private, &["api"]), (&edge, &[])]);
            rt.create_container(&spec).await.unwrap();
            let err = rt.create_container(&spec).await.unwrap_err();
            assert!(matches!(err, RuntimeError::Conflict(_)), "{err:?}");

            let info = rt.inspect_container(&name).await.unwrap().unwrap();
            assert_eq!(info.state, ContainerState::Created);
            let mut expected_networks = vec![edge.clone(), private.clone()];
            expected_networks.sort();
            assert_eq!(info.networks, expected_networks);
            assert_eq!(
                info.labels.get(labels::SERVICE).map(String::as_str),
                Some("whoami")
            );

            rt.start_container(&name).await.unwrap();
            rt.start_container(&name).await.unwrap(); // idempotent
            let info = rt.inspect_container(&name).await.unwrap().unwrap();
            assert_eq!(info.state, ContainerState::Running);

            let listed = rt
                .list_containers(&Labels::from([(
                    labels::SERVICE.to_owned(),
                    "whoami".to_owned(),
                )]))
                .await
                .unwrap();
            assert_eq!(
                listed.iter().map(|c| c.name.as_str()).collect::<Vec<_>>(),
                [name.as_str()]
            );

            // whoami logs its listening port on startup.
            let mut found = false;
            for _ in 0..50 {
                let lines: Vec<_> = rt
                    .logs(
                        &name,
                        LogOptions {
                            tail: Some(20),
                            ..LogOptions::default()
                        },
                    )
                    .try_collect()
                    .await
                    .unwrap();
                if lines.iter().any(|l| l.message.contains("80")) {
                    assert!(
                        lines
                            .iter()
                            .all(|l| l.at.is_some() && !l.message.ends_with('\n')),
                        "lines carry Docker's timestamp, not its prefix: {lines:?}"
                    );
                    found = true;
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            assert!(found, "expected whoami startup log line");

            let stats = rt.stats(&name).await.unwrap();
            assert!(stats.memory_usage_bytes > 0);
            assert_eq!(stats.memory_limit_bytes, 64 * 1024 * 1024);

            rt.stop_container(&name, Duration::from_secs(1))
                .await
                .unwrap();
            rt.stop_container(&name, Duration::from_secs(1))
                .await
                .unwrap(); // idempotent
            let info = rt.inspect_container(&name).await.unwrap().unwrap();
            assert_eq!(info.state, ContainerState::Exited);
            assert!(info.exit_code.is_some());

            rt.remove_container(&name, false).await.unwrap();
            assert!(rt.inspect_container(&name).await.unwrap().is_none());
            rt.remove_container(&name, false).await.unwrap(); // idempotent
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn unmanaged_containers_are_never_touched() {
    TestScope::new()
        .run(async |scope| {
            let rt = &scope.runtime;
            ensure_whoami(scope).await;
            let name = scope.name("unmanaged");
            create_unmanaged_container(scope, &name).await;

            for result in [
                rt.start_container(&name).await,
                rt.stop_container(&name, Duration::from_secs(1)).await,
                rt.remove_container(&name, true).await,
                rt.inspect_container(&name).await.map(drop),
                rt.stats(&name).await.map(drop),
            ] {
                assert!(
                    matches!(result, Err(RuntimeError::NotManaged(_))),
                    "{result:?}"
                );
            }
            let err = rt
                .logs(&name, LogOptions::default())
                .next()
                .await
                .unwrap()
                .unwrap_err();
            assert!(matches!(err, RuntimeError::NotManaged(_)), "{err:?}");
            assert_eq!(rt.list_containers(&Labels::new()).await.unwrap(), vec![]);

            // Joining an unmanaged (or missing) network is refused as well.
            let spec = whoami_spec(&scope.name("orphan"), &[(&scope.name("missing"), &[])]);
            let err = rt.create_container(&spec).await.unwrap_err();
            assert!(matches!(err, RuntimeError::NotFound(_)), "{err:?}");

            // The container is still there, untouched.
            let raw = scope.docker.inspect_container(&name, None).await.unwrap();
            assert_eq!(raw.name.as_deref(), Some(format!("/{name}").as_str()));
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn events_stream_reports_managed_containers() {
    TestScope::new()
        .run(async |scope| {
            let rt = &scope.runtime;
            ensure_whoami(scope).await;
            let net = scope.name("events");
            rt.ensure_network(&network(&net, false)).await.unwrap();
            let mut events = rt.events();
            // Give the daemon a moment to register the subscription.
            tokio::time::sleep(Duration::from_millis(300)).await;

            let name = scope.name("evt");
            rt.create_container(&whoami_spec(&name, &[(&net, &[])])).await.unwrap();
            rt.start_container(&name).await.unwrap();

            let mut kinds = Vec::new();
            let deadline = tokio::time::sleep(Duration::from_secs(20));
            tokio::pin!(deadline);
            while !kinds.contains(&ContainerEventKind::Start) {
                tokio::select! {
                    () = &mut deadline => panic!("no start event, got {kinds:?}"),
                    event = events.next() => {
                        let event = event.unwrap().unwrap();
                        if event.name == name {
                            assert_eq!(event.labels.get(labels::MANAGED).map(String::as_str), Some("true"));
                            kinds.push(event.kind);
                        }
                    }
                }
            }
            assert_eq!(kinds.first(), Some(&ContainerEventKind::Create));
        })
        .await;
}

#[tokio::test]
#[ignore = "requires Docker"]
async fn image_pruning_is_restricted_to_labels() {
    TestScope::new()
        .run(async |scope| {
            let rt = &scope.runtime;
            ensure_whoami(scope).await;
            let net = scope.name("prune");
            rt.ensure_network(&network(&net, false)).await.unwrap();
            let name = scope.name("to-commit");
            rt.create_container(&whoami_spec(&name, &[(&net, &[])]))
                .await
                .unwrap();

            // Build a throwaway image carrying this run's labels.
            let repo = scope.name("img");
            let label_change = format!(
                "LABEL {}=true {}={}",
                labels::TEST,
                common::RUN_LABEL,
                scope.prefix
            );
            scope
                .docker
                .commit_container(
                    CommitContainerOptions {
                        container: Some(name.clone()),
                        repo: Some(repo.clone()),
                        tag: Some("latest".to_owned()),
                        changes: Some(label_change),
                        ..Default::default()
                    },
                    ContainerConfig::default(),
                )
                .await
                .unwrap();
            let committed = ImageRef::new(format!("{repo}:latest")).unwrap();
            assert!(rt.image_exists(&committed).await.unwrap());

            let filter = ImagePruneFilter::new(
                Labels::from([(common::RUN_LABEL.to_owned(), scope.prefix.clone())]),
                false,
            )
            .unwrap();
            let report = rt.prune_images(&filter).await.unwrap();
            assert!(!report.deleted.is_empty(), "{report:?}");
            assert!(!rt.image_exists(&committed).await.unwrap());
            // The base image is untouched.
            assert!(
                rt.image_exists(&ImageRef::new(WHOAMI).unwrap())
                    .await
                    .unwrap()
            );
        })
        .await;
}
