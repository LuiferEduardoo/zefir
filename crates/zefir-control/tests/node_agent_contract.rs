//! The `NodeAgent` contract: every behavior runs against the embedded agent
//! (`InProcessAgent`) and against a remote agent (`RemoteAgent` over a real
//! agent session on an in-memory duplex), which must behave alike.
//!
//! The only difference is where the deployment history is written: the
//! embedded deployer writes `cp.db` itself, while a remote node's snapshots
//! reach it through the outbox and the progress sink. Both are observed through
//! `cp.db`.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod support;

use futures_util::StreamExt as _;
use zefir_agent::AgentError;
use zefir_agent::node::{monitoring_disabled, shedding_disabled};
use zefir_domain::monitor::{MetricSubject, MetricsQuery};
use zefir_domain::ports::{
    ContainerState, DeploymentRepository as _, LogLine, LogOptions, LogStream,
    ReleaseRepository as _, RouteTarget,
};
use zefir_domain::shedding::ShedPolicy;
use zefir_domain::{DeploymentStatus, RegistryAuth, RegistryHost, SecretValue, Timestamp};

use support::{SECRET, Subject};

/// Runs each listed scenario against both agents.
macro_rules! contract {
    ($($scenario:ident),+ $(,)?) => {
        mod in_process {
            $(
                #[tokio::test]
                async fn $scenario() {
                    super::$scenario(super::support::in_process().await).await;
                }
            )+
        }

        mod remote {
            $(
                #[tokio::test]
                async fn $scenario() {
                    super::$scenario(super::support::remote().await).await;
                }
            )+
        }
    };
}

contract! {
    deploy_runs_to_success_and_is_recorded,
    failed_deploy_rolls_back_and_is_recorded,
    lifecycle_commands_drive_the_live_container,
    remove_drops_containers_and_route,
    commands_on_a_never_deployed_service_fail_alike,
    logs_stream_the_live_container,
    queries_and_shedding_without_monitor_or_shedder_fail_alike,
    private_images_are_pulled_with_the_request_credential,
}

/// Deploys `image` of a fresh `api` service and returns its definition.
async fn deployed(subject: &Subject, image: &str) -> zefir_agent::ServiceDefinition {
    let definition = subject.db.service("api").await;
    let request = subject.db.queue(&definition, image).await;
    let id = request.deployment.id;
    let done = subject.agent.deploy(request.clone()).await.unwrap();
    assert_eq!(done.status, DeploymentStatus::Succeeded);
    subject
        .db
        .wait_status(id, DeploymentStatus::Succeeded)
        .await;
    request.definition
}

fn secret_of(subject: &Subject, container: &str) -> String {
    let state = subject.fakes.runtime.state.lock().unwrap();
    state.containers[container]
        .spec
        .env
        .iter()
        .find(|(key, _)| key.as_str() == "DATABASE_URL")
        .map(|(_, value)| value.to_owned())
        .unwrap()
}

async fn deploy_runs_to_success_and_is_recorded(subject: Subject) {
    let definition = subject.db.service("api").await;
    let request = subject.db.queue(&definition, "acme/api:1").await;
    let id = request.deployment.id;
    let release = request.release.id;

    let done = subject.agent.deploy(request).await.unwrap();
    assert_eq!(done.id, id);
    assert_eq!(done.status, DeploymentStatus::Succeeded);
    assert!(done.finished_at.is_some());

    // One running container with the secret opened, behind its route.
    let running = subject.fakes.running();
    assert_eq!(running.len(), 1, "{running:?}");
    assert_eq!(secret_of(&subject, &running[0]), SECRET);
    assert!(
        subject
            .fakes
            .proxy
            .routes
            .lock()
            .unwrap()
            .values()
            .any(|r| matches!(r.target, RouteTarget::Upstreams(_)))
    );

    // `cp.db` follows: final status, the events and the live release.
    subject
        .db
        .wait_status(id, DeploymentStatus::Succeeded)
        .await;
    support::eventually("the final event in cp.db", || async {
        let events = subject.db.deployments.events(id).await.unwrap();
        events.last().map(|e| e.status) == Some(DeploymentStatus::Succeeded)
    })
    .await;
    support::eventually("the release to be live in cp.db", || async {
        subject
            .db
            .releases
            .get(release)
            .await
            .unwrap()
            .is_some_and(|r| r.deployed_at.is_some())
    })
    .await;
}

async fn private_images_are_pulled_with_the_request_credential(subject: Subject) {
    let auth = RegistryAuth {
        host: RegistryHost::new("ghcr.io").unwrap(),
        username: "acme-bot".to_owned(),
        password: SecretValue::new("ghp_contract-canary"),
    };
    let image = "ghcr.io/acme/api:1";
    subject
        .fakes
        .runtime
        .state
        .lock()
        .unwrap()
        .private_images
        .insert(image.to_owned(), auth.clone());
    let definition = subject.db.service("api").await;

    // Without the credential the pull is refused.
    let request = subject.db.queue(&definition, image).await;
    let done = subject.agent.deploy(request).await.unwrap();
    assert_eq!(done.status, DeploymentStatus::Failed);
    assert!(done.error.unwrap().contains("unauthorized"));

    // With it (embedded: in memory; remote: inside the `Deploy` command).
    let mut request = subject.db.queue(&definition, image).await;
    request.registry_auth = Some(auth.clone());
    let id = request.deployment.id;
    let done = subject.agent.deploy(request).await.unwrap();
    assert_eq!(done.status, DeploymentStatus::Succeeded, "{:?}", done.error);
    subject
        .db
        .wait_status(id, DeploymentStatus::Succeeded)
        .await;
    assert_eq!(
        subject.fakes.runtime.state.lock().unwrap().pull_auths,
        [None, Some(auth)]
    );
}

async fn failed_deploy_rolls_back_and_is_recorded(subject: Subject) {
    let definition = deployed(&subject, "acme/api:1").await;
    subject
        .fakes
        .prober
        .unhealthy_images
        .lock()
        .unwrap()
        .insert("acme/api:2".to_owned());
    let request = subject.db.queue(&definition, "acme/api:2").await;
    let id = request.deployment.id;

    let done = subject.agent.deploy(request).await.unwrap();
    assert_eq!(done.status, DeploymentStatus::Failed);
    assert!(done.error.is_some());

    // The previous release keeps serving.
    let running = subject.fakes.running();
    assert_eq!(running.len(), 1, "{running:?}");
    let image = subject.fakes.runtime.state.lock().unwrap().containers[&running[0]]
        .spec
        .image
        .to_string();
    assert_eq!(image, "acme/api:1");
    subject.db.wait_status(id, DeploymentStatus::Failed).await;
}

async fn lifecycle_commands_drive_the_live_container(subject: Subject) {
    let definition = deployed(&subject, "acme/api:1").await;
    let container = subject.fakes.running().remove(0);
    let state = |subject: &Subject| {
        subject.fakes.runtime.state.lock().unwrap().containers[&container].state
    };

    subject.agent.stop(definition.clone()).await.unwrap();
    assert_ne!(state(&subject), ContainerState::Running);
    assert!(
        subject
            .fakes
            .proxy
            .routes
            .lock()
            .unwrap()
            .values()
            .all(|r| r.target == RouteTarget::Maintenance)
    );

    subject.agent.start(definition.clone()).await.unwrap();
    assert_eq!(state(&subject), ContainerState::Running);

    subject.fakes.take_ops();
    subject.agent.restart(definition.clone()).await.unwrap();
    assert_eq!(state(&subject), ContainerState::Running);
    let ops = subject.fakes.take_ops();
    assert!(ops.iter().any(|op| op.starts_with("start ")), "{ops:?}");

    subject.agent.sync_route(definition).await.unwrap();
    assert!(
        subject
            .fakes
            .proxy
            .routes
            .lock()
            .unwrap()
            .values()
            .any(|r| matches!(r.target, RouteTarget::Upstreams(_)))
    );
}

async fn remove_drops_containers_and_route(subject: Subject) {
    let definition = deployed(&subject, "acme/api:1").await;
    subject.agent.remove(definition).await.unwrap();
    assert_eq!(subject.fakes.runtime.names(), Vec::<String>::new());
    assert!(subject.fakes.proxy.routes.lock().unwrap().is_empty());
}

async fn commands_on_a_never_deployed_service_fail_alike(subject: Subject) {
    let definition = subject.db.service("api").await;
    let err = subject.agent.start(definition.clone()).await.unwrap_err();
    assert!(matches!(err, AgentError::NotDeployed(_)), "{err:?}");
    assert_eq!(err.to_string(), "service `api` has not been deployed yet");
    let err = subject.agent.restart(definition).await.unwrap_err();
    assert!(matches!(err, AgentError::NotDeployed(_)), "{err:?}");
    assert_eq!(subject.fakes.runtime.names(), Vec::<String>::new());
}

async fn logs_stream_the_live_container(subject: Subject) {
    let definition = deployed(&subject, "acme/api:1").await;
    let container = subject.fakes.running().remove(0);
    let lines: Vec<LogLine> = (0..3)
        .map(|i| LogLine {
            stream: if i == 1 {
                LogStream::Stderr
            } else {
                LogStream::Stdout
            },
            message: format!("line {i}"),
            at: Some(Timestamp::from_millis(i)),
        })
        .collect();
    subject
        .fakes
        .runtime
        .state
        .lock()
        .unwrap()
        .logs
        .insert(container, lines.clone());

    let options = LogOptions {
        follow: false,
        tail: None,
        since: None,
    };
    let read: Vec<LogLine> = subject
        .agent
        .logs(definition, options)
        .await
        .unwrap()
        .map(Result::unwrap)
        .collect()
        .await;
    assert_eq!(read, lines);
}

async fn queries_and_shedding_without_monitor_or_shedder_fail_alike(subject: Subject) {
    let unavailable = |err: AgentError| match err {
        AgentError::Unavailable(message) => message,
        other => panic!("expected `Unavailable`, got {other:?}"),
    };
    let monitoring = monitoring_disabled().to_string();
    let shedding = shedding_disabled().to_string();

    assert_eq!(
        unavailable(subject.agent.health().await.unwrap_err()),
        monitoring
    );
    let query = MetricsQuery {
        subject: MetricSubject::Host,
        from: Timestamp::EPOCH,
        to: Timestamp::from_millis(60_000),
        resolution: None,
    };
    assert_eq!(
        unavailable(subject.agent.metrics(query).await.unwrap_err()),
        monitoring
    );
    assert_eq!(
        unavailable(subject.agent.shedding().await.unwrap_err()),
        shedding
    );
    assert_eq!(
        unavailable(
            subject
                .agent
                .set_shed_policy(ShedPolicy::default())
                .await
                .unwrap_err()
        ),
        shedding
    );
    assert_eq!(
        unavailable(subject.agent.reset_shed_policy().await.unwrap_err()),
        shedding
    );
    assert_eq!(
        unavailable(subject.agent.release_all_shed().await.unwrap_err()),
        shedding
    );
    assert_eq!(
        unavailable(subject.agent.pause_shedding(true).await.unwrap_err()),
        shedding
    );
}
