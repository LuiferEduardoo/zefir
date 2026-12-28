//! Placement end to end: a Control Plane serving two remote nodes with the real
//! agent session (and, for the embedded agent's workloads, a local node). The
//! desired state each node caches follows the services placed on it: after
//! `Welcome`, on service, secret and tag changes; nodes that lose a service
//! have it removed.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::too_many_lines)]

mod support;

use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};
use tempfile::TempDir;
use tonic::transport::Channel;
use zefir_adapters::crypto::Argon2idHasher;
use zefir_adapters::sqlite::{
    SqliteApiTokenRepository, SqliteAuditRepository, SqliteDomainRepository,
    SqliteProjectRepository, SqliteSecretRepository, SqliteServiceRepository,
    SqliteSessionRepository, SqliteUserRepository, SqliteWebhookRepository,
};
use zefir_agent::monitor::WorkloadSource as _;
use zefir_agent::remote::{Dial, SessionError};
use zefir_agent::{AgentError, DeployRequest, ServiceDefinition};
use zefir_control::agent::NodeAgent;
use zefir_control::app::Rollout;
use zefir_control::app::{
    AppError, ControlOptions, ControlPlane, LocalAgent, NODE_OFFLINE, ProjectInput, Repositories,
    RepositoryWorkloads, SecretTarget,
};
use zefir_control::fleet::DirectoryEntry;
use zefir_control::webhook::sign;
use zefir_domain::ports::{DesiredStateRepository as _, ManualClock, NodeRepository as _};
use zefir_domain::{
    DeployTrigger, Deployment, DeploymentStatus, Node, NodeId, NodeName, NodeTag, PlacementTargets,
    RolloutStatus, SecretValue, ServiceId, Timestamp,
};

use support::{Cp, CpDb, Network, RemoteNode, ScriptedAgent, eventually, fleet_config};

/// The embedded agent of the local node: accepts everything, runs nothing.
struct Idle;

#[async_trait]
impl NodeAgent for Idle {
    fn supports_path_routing(&self) -> bool {
        true
    }
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        Ok(request.deployment)
    }
    async fn recover(
        &self,
        deployment: Deployment,
        _definition: ServiceDefinition,
    ) -> Result<Deployment, AgentError> {
        Ok(deployment)
    }
    async fn start(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
    async fn stop(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
    async fn restart(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
    async fn remove(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
    async fn sync_route(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
}

fn tags(list: &[&str]) -> BTreeSet<NodeTag> {
    list.iter().map(|t| NodeTag::new(*t).unwrap()).collect()
}

/// A Control Plane, its fleet server and two remote nodes: `edge-1`
/// (`prod`) and `edge-2` (`prod`, `arm64`), not started.
struct Harness {
    app: Arc<ControlPlane>,
    db: CpDb,
    network: Arc<Network>,
    edge1: Node,
    edge2: Node,
    cp: Cp,
    _dir: TempDir,
}

async fn harness(local: bool) -> Harness {
    let dir = TempDir::new().unwrap();
    let db = CpDb::open(&dir).await;
    let network = Arc::new(Network::default());
    let pool = db.pool.clone();
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        registries: Arc::new(
            zefir_adapters::sqlite::SqliteRegistryCredentialRepository::new(pool.clone()),
        ),
        releases: db.releases.clone(),
        deployments: db.deployments.clone(),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
        nodes: db.nodes.clone(),
    };
    let app = Arc::new(ControlPlane::new(
        repos,
        db.cipher.clone(),
        Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
        Arc::new(ManualClock::new(Timestamp::from_millis(1_000_000))),
        ControlOptions::default(),
    ));
    let mut nodes = Vec::new();
    for (name, list) in [
        ("edge-1", &["prod"][..]),
        ("edge-2", &["prod", "arm64"][..]),
    ] {
        let node = Node {
            id: NodeId::generate(),
            name: NodeName::new(name).unwrap(),
            tags: tags(list),
            created_at: Timestamp::EPOCH,
        };
        db.nodes.insert(&node).await.unwrap();
        nodes.push(node);
    }
    let local = local.then(|| LocalAgent {
        name: NodeName::new("main").unwrap(),
        agent: Arc::new(Idle),
    });
    app.start_fleet(local).await.unwrap();
    let cp = Cp::start(&db, &network, fleet_config(), Some(app.desired_source()));
    app.attach_remote_nodes(&cp.fleet).await.unwrap();
    app.create_project(ProjectInput {
        name: "shop".to_owned(),
        display_name: None,
        internal_network: false,
    })
    .await
    .unwrap();
    let edge2 = nodes.pop().unwrap();
    let edge1 = nodes.pop().unwrap();
    Harness {
        app,
        db,
        network,
        edge1,
        edge2,
        cp,
        _dir: dir,
    }
}

impl Harness {
    /// Starts the agent of `node` and waits until it holds a session.
    async fn connect(&self, node: &Node) -> RemoteNode {
        let remote = RemoteNode::start(node.id, &self.network).await;
        eventually("the node to connect", || async {
            self.db
                .nodes
                .get(node.id)
                .await
                .unwrap()
                .is_some_and(|r| r.status.is_online())
        })
        .await;
        remote
    }

    /// Creates `shop/<name>` (public, port 8080) with `placement`.
    async fn service(&self, name: &str, placement: Value) -> ServiceId {
        let (service, _) = self
            .app
            .create_service(
                "shop",
                serde_json::from_value(json!({
                    "name": name,
                    "image": "acme/api:1",
                    "port": 8080,
                    "placement": placement,
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        service.id
    }

    /// Replaces the placement of `shop/<name>`.
    async fn place(&self, name: &str, placement: Value) {
        self.app
            .update_service(
                "shop",
                name,
                serde_json::from_value(json!({
                    "image": "acme/api:1",
                    "port": 8080,
                    "placement": placement,
                }))
                .unwrap(),
            )
            .await
            .unwrap();
    }
}

/// Creates or updates `shop/<name>` with `domains` and `placement`.
async fn save(
    h: &Harness,
    name: &str,
    domains: &[&str],
    placement: Value,
) -> Result<ServiceId, AppError> {
    let exists = h.app.service("shop", name).await.is_ok();
    let mut body = json!({
        "image": "acme/api:1",
        "port": 8080,
        "domains": domains,
        "placement": placement,
    });
    let (service, _) = if exists {
        let input = serde_json::from_value(body).unwrap();
        h.app.update_service("shop", name, input).await?
    } else {
        body["name"] = json!(name);
        let input = serde_json::from_value(body).unwrap();
        h.app.create_service("shop", input).await?
    };
    Ok(service.id)
}

/// The message of a refusal with `409`.
fn conflict<T: std::fmt::Debug>(result: Result<T, AppError>) -> String {
    match result.unwrap_err() {
        AppError::Conflict(message) => message,
        other => panic!("{other:?}"),
    }
}

/// Whether `node` caches `service` in its desired state.
async fn caches(node: &RemoteNode, service: ServiceId) -> bool {
    node.desired.get(service).await.unwrap().is_some()
}

#[tokio::test]
async fn services_without_a_placement_need_one_on_a_fleet_of_remote_nodes() {
    let h = harness(false).await;
    h.service("api", Value::Null).await;
    let err = h
        .app
        .deploy("shop", "api", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, AppError::Conflict(message) if message.contains("set a placement")),
        "{err}"
    );
    let err = h.app.start_service("shop", "api", None).await.unwrap_err();
    assert!(matches!(err, AppError::Conflict(_)), "{err}");
}

#[tokio::test]
async fn a_node_receives_its_services_after_welcome() {
    let h = harness(false).await;
    let arm = h.service("arm", json!("tags:arm64")).await;
    let prod = h.service("prod", json!("tags:prod")).await;
    let edge1 = h.connect(&h.edge1).await;
    let edge2 = h.connect(&h.edge2).await;
    eventually("edge-2 to cache both services", || async {
        caches(&edge2, arm).await && caches(&edge2, prod).await
    })
    .await;
    eventually("edge-1 to cache the prod service", || async {
        caches(&edge1, prod).await
    })
    .await;
    assert!(!caches(&edge1, arm).await, "edge-1 has no arm64 tag");
}

#[tokio::test]
async fn intent_changes_push_the_desired_state_to_the_affected_nodes() {
    let h = harness(false).await;
    let edge1 = h.connect(&h.edge1).await;
    let edge2 = h.connect(&h.edge2).await;

    // A new service reaches the node it is placed on.
    let api = h.service("api", json!("node:edge-2")).await;
    eventually("edge-2 to cache the new service", || async {
        caches(&edge2, api).await
    })
    .await;
    assert!(!caches(&edge1, api).await);

    // A secret change does not move the revision, but is pushed too.
    let referencing = json!({
        "image": "acme/api:1",
        "port": 8080,
        "secrets": ["TOKEN"],
    });
    h.app
        .update_service("shop", "api", serde_json::from_value(referencing).unwrap())
        .await
        .unwrap();
    let secret_keys = || async {
        edge2
            .desired
            .get(api)
            .await
            .unwrap()
            .map(|cached| {
                cached
                    .secrets
                    .iter()
                    .map(|s| s.key.to_string())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default()
    };
    eventually("edge-2 to cache the new definition", || async {
        edge2
            .desired
            .get(api)
            .await
            .unwrap()
            .is_some_and(|cached| !cached.spec.service.secrets.is_empty())
    })
    .await;
    assert!(secret_keys().await.is_empty(), "no secret set yet");
    h.app
        .set_secret(
            SecretTarget::Project("shop"),
            "TOKEN",
            SecretValue::new("s3cr3t"),
        )
        .await
        .unwrap();
    eventually("edge-2 to cache the secret", || async {
        secret_keys().await == ["TOKEN"]
    })
    .await;
    h.app
        .delete_secret(SecretTarget::Project("shop"), "TOKEN")
        .await
        .unwrap();
    eventually("edge-2 to drop the deleted secret", || async {
        secret_keys().await.is_empty()
    })
    .await;
    // No placement in the body keeps it.
    h.app
        .update_service(
            "shop",
            "api",
            serde_json::from_value(json!({ "image": "acme/api:1", "port": 8080 })).unwrap(),
        )
        .await
        .unwrap();

    // Deployed there, then moved: edge-2 removes its container and forgets
    // the service, edge-1 caches it (it runs after the next deployment).
    let deployment = h
        .app
        .deploy("shop", "api", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap()
        .first()
        .cloned()
        .unwrap();
    assert_eq!(deployment.node_id, Some(h.edge2.id));
    h.db.wait_status(deployment.id, DeploymentStatus::Succeeded)
        .await;
    assert_eq!(edge2.fakes.running().len(), 1);
    h.place("api", json!("node:edge-1")).await;
    eventually("edge-2 to remove the service", || async {
        !caches(&edge2, api).await && edge2.fakes.running().is_empty()
    })
    .await;
    eventually("edge-1 to cache the moved service", || async {
        caches(&edge1, api).await
    })
    .await;
    assert!(edge1.fakes.running().is_empty(), "nothing deployed yet");

    // Deleting the service drops it everywhere.
    h.app.delete_service("shop", "api").await.unwrap();
    eventually("edge-1 to forget the deleted service", || async {
        !caches(&edge1, api).await
    })
    .await;
}

#[tokio::test]
async fn tag_changes_move_tag_placed_services() {
    let h = harness(false).await;
    let edge1 = h.connect(&h.edge1).await;
    let edge2 = h.connect(&h.edge2).await;
    let arm = h.service("arm", json!("tags:arm64")).await;
    eventually("edge-2 to cache the arm64 service", || async {
        caches(&edge2, arm).await
    })
    .await;

    let record = h
        .app
        .set_node_tags("edge-1", &["arm64".to_owned(), "prod".to_owned()])
        .await
        .unwrap();
    assert_eq!(record.node.tags, tags(&["arm64", "prod"]));
    eventually("edge-1 to cache the arm64 service", || async {
        caches(&edge1, arm).await
    })
    .await;

    h.app
        .set_node_tags("edge-2", &["prod".to_owned()])
        .await
        .unwrap();
    eventually("edge-2 to drop the arm64 service", || async {
        !caches(&edge2, arm).await
    })
    .await;
    assert_eq!(
        h.db.nodes.get(h.edge2.id).await.unwrap().unwrap().node.tags,
        tags(&["prod"])
    );

    // Unknown and revoked nodes, bad tags.
    assert!(matches!(
        h.app.set_node_tags("ghost", &[]).await.unwrap_err(),
        AppError::NotFound(_)
    ));
    assert!(matches!(
        h.app
            .set_node_tags("edge-1", &["Bad".to_owned()])
            .await
            .unwrap_err(),
        AppError::Invalid(_)
    ));
    h.app.revoke_node("edge-2").await.unwrap();
    assert!(matches!(
        h.app.set_node_tags("edge-2", &[]).await.unwrap_err(),
        AppError::Conflict(_)
    ));
}

#[tokio::test]
async fn the_embedded_agent_only_runs_services_placed_on_the_local_node() {
    let h = harness(true).await;
    for (name, placement) in [
        ("default", Value::Null),
        ("local", json!("node:main")),
        ("edge", json!("node:edge-1")),
        ("arm", json!("tags:arm64")),
    ] {
        h.service(name, placement).await;
    }
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(h.db.pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(h.db.pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(h.db.pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(h.db.pool.clone())),
        registries: Arc::new(
            zefir_adapters::sqlite::SqliteRegistryCredentialRepository::new(h.db.pool.clone()),
        ),
        releases: h.db.releases.clone(),
        deployments: h.db.deployments.clone(),
        tokens: Arc::new(SqliteApiTokenRepository::new(h.db.pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(h.db.pool.clone())),
        users: Arc::new(SqliteUserRepository::new(h.db.pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(h.db.pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(h.db.pool.clone())),
        nodes: h.db.nodes.clone(),
    };
    let names = |definitions: Vec<ServiceDefinition>| {
        definitions
            .into_iter()
            .map(|d| d.service.name.to_string())
            .collect::<Vec<_>>()
    };
    let workloads = RepositoryWorkloads::new(repos);
    assert_eq!(
        names(workloads.services().await.unwrap()),
        ["default", "local"]
    );

    // Tag the local node: the arm64 service follows.
    h.app
        .set_node_tags("main", &["arm64".to_owned()])
        .await
        .unwrap();
    assert_eq!(
        names(workloads.services().await.unwrap()),
        ["arm", "default", "local"]
    );

    // The default service deploys to the local node, the others where placed.
    let deployment = h
        .app
        .deploy("shop", "default", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap()
        .first()
        .cloned()
        .unwrap();
    let local = h.app.fleet().local().unwrap().id;
    assert_eq!(deployment.node_id, Some(local));
    // The arm64 service runs on the local node and on edge-2, which has no
    // session: its deployment fails at once, the local one proceeds.
    let rollout = h
        .app
        .deploy("shop", "arm", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap();
    let nodes: Vec<_> = rollout
        .deployments
        .iter()
        .map(|d| (d.node.as_ref().unwrap().to_string(), d.deployment.status))
        .collect();
    assert_eq!(
        nodes,
        [
            ("edge-2".to_owned(), DeploymentStatus::Failed),
            ("main".to_owned(), DeploymentStatus::Queued),
        ]
    );
    // edge-1 is attached but has no session: the deployment is recorded on
    // it and fails at once (decision 3).
    let queued = h
        .app
        .deploy("shop", "edge", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap()
        .first()
        .cloned()
        .unwrap();
    assert_eq!(queued.status, DeploymentStatus::Failed);
    assert_eq!(queued.error.as_deref(), Some(NODE_OFFLINE));
    assert_eq!(queued.node_id, Some(h.edge1.id));
    h.app.shutdown().await;
}

/// The nodes and statuses of a rollout's deployments, by node name.
fn nodes_of(rollout: &Rollout) -> Vec<(String, DeploymentStatus)> {
    rollout
        .deployments
        .iter()
        .map(|d| (d.node.as_ref().unwrap().to_string(), d.deployment.status))
        .collect()
}

/// Waits until every deployment of `rollout` is finished in `cp.db` and
/// returns the rollout as recorded.
async fn finished(h: &Harness, rollout: &Rollout) -> Rollout {
    eventually("the rollout to finish", || async {
        h.app
            .rollout(rollout.id)
            .await
            .unwrap()
            .0
            .status()
            .is_finished()
    })
    .await;
    h.app.rollout(rollout.id).await.unwrap().0
}

#[tokio::test]
async fn deploys_and_rollbacks_fan_out_to_every_placed_node() {
    let h = harness(false).await;
    let edge1 = h.connect(&h.edge1).await;
    let edge2 = h.connect(&h.edge2).await;
    h.service("api", json!("tags:prod")).await;

    let first = h
        .app
        .deploy("shop", "api", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap();
    assert_eq!(
        nodes_of(&first),
        [
            ("edge-1".to_owned(), DeploymentStatus::Queued),
            ("edge-2".to_owned(), DeploymentStatus::Queued),
        ]
    );
    let deployments: Vec<_> = first.deployments.iter().map(|d| &d.deployment).collect();
    assert!(
        deployments
            .iter()
            .all(|d| d.rollout_id == Some(first.id) && d.release_id == deployments[0].release_id),
        "one rollout, one release"
    );
    assert_eq!(deployments[0].node_id, Some(h.edge1.id));
    assert_eq!(deployments[1].node_id, Some(h.edge2.id));
    let done = finished(&h, &first).await;
    assert_eq!(done.status(), RolloutStatus::Succeeded);
    let (_, release, service) = h.app.rollout(first.id).await.unwrap();
    assert_eq!(release.image.as_str(), "acme/api:2");
    assert_eq!(service.name.as_str(), "api");
    assert_eq!(edge1.fakes.running().len(), 1);
    assert_eq!(edge2.fakes.running().len(), 1);

    // The deploy lock is per (service, node): edge-2 holds its deployment
    // at the probe, so the next rollout is refused, naming the node.
    edge2.fakes.probe_gate.close();
    let second = h
        .app
        .deploy("shop", "api", "acme/api:3", DeployTrigger::Manual)
        .await
        .unwrap();
    edge2.fakes.probe_gate.held().await;
    h.db.wait_status(
        second.deployments[0].deployment.id,
        DeploymentStatus::Succeeded,
    )
    .await;
    let err = h
        .app
        .deploy("shop", "api", "acme/api:4", DeployTrigger::Manual)
        .await
        .unwrap_err();
    assert!(
        matches!(&err, AppError::Conflict(message) if message.contains("edge-2")),
        "{err}"
    );
    edge2.fakes.probe_gate.open();
    assert_eq!(
        finished(&h, &second).await.status(),
        RolloutStatus::Succeeded
    );

    // A rollback redeploys the previous release on every node.
    let rollback = h.app.rollback("shop", "api", None).await.unwrap();
    assert_eq!(rollback.deployments.len(), 2);
    let done = finished(&h, &rollback).await;
    assert_eq!(done.status(), RolloutStatus::Succeeded);
    for d in &done.deployments {
        assert_eq!(d.deployment.trigger, DeployTrigger::Rollback);
        assert_eq!(d.deployment.release_id, deployments[0].release_id);
    }
    h.app.shutdown().await;
}

/// The networks `node`'s runtime holds.
fn networks(node: &RemoteNode) -> Vec<String> {
    node.fakes
        .runtime
        .state
        .lock()
        .unwrap()
        .networks
        .iter()
        .map(|n| n.name.clone())
        .collect()
}

#[tokio::test]
async fn deleting_a_project_removes_its_network_on_every_node() {
    let h = harness(false).await;
    let edge1 = h.connect(&h.edge1).await;
    let edge2 = h.connect(&h.edge2).await;
    h.service("api", json!("tags:prod")).await;
    h.service("web", json!("tags:arm64")).await;
    for service in ["api", "web"] {
        let rollout = h
            .app
            .deploy("shop", service, "acme/api:2", DeployTrigger::Manual)
            .await
            .unwrap();
        assert_eq!(
            finished(&h, &rollout).await.status(),
            RolloutStatus::Succeeded
        );
    }
    assert!(networks(&edge1).contains(&"zefir-p-shop".to_owned()));
    assert!(networks(&edge2).contains(&"zefir-p-shop".to_owned()));

    h.app.delete_project("shop").await.unwrap();

    for node in [&edge1, &edge2] {
        assert_eq!(node.fakes.running(), Vec::<String>::new());
        assert_eq!(
            networks(node),
            ["zefir-edge"],
            "the project network is gone, the shared edge network stays"
        );
    }
    h.app.shutdown().await;
}

#[tokio::test]
async fn an_offline_node_fails_at_once_and_the_rollout_is_partial() {
    let h = harness(false).await;
    let _edge1 = h.connect(&h.edge1).await;
    h.service("api", json!("tags:prod")).await;

    let rollout = h
        .app
        .deploy("shop", "api", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap();
    assert_eq!(
        nodes_of(&rollout),
        [
            ("edge-1".to_owned(), DeploymentStatus::Queued),
            ("edge-2".to_owned(), DeploymentStatus::Failed),
        ]
    );
    let offline = &rollout.deployments[1].deployment;
    assert_eq!(offline.error.as_deref(), Some(NODE_OFFLINE));
    assert!(offline.finished_at.is_some());
    let events = h.app.deployment_events(offline.id).await.unwrap();
    assert_eq!(
        events.iter().map(|e| e.status).collect::<Vec<_>>(),
        [DeploymentStatus::Queued, DeploymentStatus::Failed]
    );

    let done = finished(&h, &rollout).await;
    assert_eq!(
        nodes_of(&done),
        [
            ("edge-1".to_owned(), DeploymentStatus::Succeeded),
            ("edge-2".to_owned(), DeploymentStatus::Failed),
        ]
    );
    assert_eq!(done.status(), RolloutStatus::Partial);
    // The failed node takes no lock: the next rollout is accepted.
    let next = h
        .app
        .deploy("shop", "api", "acme/api:3", DeployTrigger::Manual)
        .await
        .unwrap();
    finished(&h, &next).await;
    h.app.shutdown().await;
}

#[tokio::test]
async fn webhook_targets_narrow_the_placement_and_never_widen_it() {
    let h = harness(false).await;
    let _edge1 = h.connect(&h.edge1).await;
    let _edge2 = h.connect(&h.edge2).await;
    h.service("api", json!("tags:prod")).await;
    let secret = h.app.rotate_webhook_secret("shop", "api").await.unwrap();
    // The Control Plane's clock is at 1 000 s.
    let hook = |body: Value| {
        let body = body.to_string();
        let signature = sign(secret.as_bytes(), 1_000, body.as_bytes());
        let app = h.app.clone();
        async move {
            app.webhook_deploy(
                "shop",
                "api",
                Some("1000"),
                Some(&signature),
                body.as_bytes(),
            )
            .await
        }
    };

    let rollout = hook(json!({ "image": "acme/api:2", "targets": { "nodes": ["edge-2"] } }))
        .await
        .unwrap();
    assert_eq!(
        nodes_of(&rollout),
        [("edge-2".to_owned(), DeploymentStatus::Queued)]
    );
    finished(&h, &rollout).await;
    let rollout = hook(json!({ "image": "acme/api:3", "targets": { "tags": ["arm64"] } }))
        .await
        .unwrap();
    assert_eq!(
        nodes_of(&rollout),
        [("edge-2".to_owned(), DeploymentStatus::Queued)]
    );
    finished(&h, &rollout).await;

    // Targets outside the placement select nothing.
    h.place("api", json!("node:edge-1")).await;
    let err = hook(json!({ "image": "acme/api:4", "targets": { "nodes": ["edge-2"] } }))
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Conflict(_)), "{err}");
    let err = hook(json!({ "image": "acme/api:4", "targets": { "tags": ["Bad"] } }))
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Invalid(_)), "{err}");
    // No targets: every placed node.
    let rollout = hook(json!({ "image": "acme/api:4" })).await.unwrap();
    assert_eq!(
        nodes_of(&rollout),
        [("edge-1".to_owned(), DeploymentStatus::Queued)]
    );
    finished(&h, &rollout).await;
    h.app.shutdown().await;
}

#[tokio::test]
async fn manual_targets_narrow_deploys_and_rollbacks() {
    let h = harness(false).await;
    let _edge1 = h.connect(&h.edge1).await;
    let _edge2 = h.connect(&h.edge2).await;
    h.service("api", json!("tags:prod")).await;
    let only = |node: &str| PlacementTargets {
        nodes: BTreeSet::from([NodeName::new(node).unwrap()]),
        tags: BTreeSet::new(),
    };

    // Every placed node, then only edge-1.
    let first = h
        .app
        .deploy("shop", "api", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap();
    finished(&h, &first).await;
    let second = h
        .app
        .deploy_to(
            "shop",
            "api",
            "acme/api:3",
            DeployTrigger::Manual,
            &only("edge-1"),
        )
        .await
        .unwrap();
    assert_eq!(
        nodes_of(&second),
        [("edge-1".to_owned(), DeploymentStatus::Queued)]
    );
    finished(&h, &second).await;

    // The rollback narrows the same way, and never widens.
    let rollback = h
        .app
        .rollback_to("shop", "api", None, &only("edge-1"))
        .await
        .unwrap();
    assert_eq!(
        nodes_of(&rollback),
        [("edge-1".to_owned(), DeploymentStatus::Queued)]
    );
    finished(&h, &rollback).await;
    let err = h
        .app
        .rollback_to("shop", "api", None, &only("edge-9"))
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Conflict(_)), "{err}");
    let err = h
        .app
        .deploy_to(
            "shop",
            "api",
            "acme/api:4",
            DeployTrigger::Manual,
            &only("edge-9"),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Conflict(_)), "{err}");
    h.app.shutdown().await;
}

/// A dial over the test network that can be unplugged: the node cannot
/// reconnect while it is.
struct Plug {
    network: Arc<Network>,
    node: NodeId,
    up: AtomicBool,
}

#[async_trait]
impl Dial for Plug {
    async fn dial(&self) -> Result<Channel, SessionError> {
        if !self.up.load(Ordering::SeqCst) {
            return Err(SessionError::Dial("unplugged".to_owned()));
        }
        self.network
            .channel(self.node)
            .await
            .map_err(|err| SessionError::Dial(err.to_string()))
    }
}

#[tokio::test]
async fn a_node_offline_when_it_lost_a_service_removes_it_on_reconnect() {
    let h = harness(false).await;
    let _edge1 = h.connect(&h.edge1).await;
    let plug = Arc::new(Plug {
        network: Arc::clone(&h.network),
        node: h.edge2.id,
        up: AtomicBool::new(true),
    });
    let edge2 = RemoteNode::start_with_dial(h.edge2.id, plug.clone()).await;
    eventually("edge-2 to connect", || async {
        h.cp.fleet.is_connected(h.edge2.id)
    })
    .await;
    let api = h.service("api", json!("node:edge-2")).await;
    let rollout = h
        .app
        .deploy("shop", "api", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap();
    assert_eq!(
        finished(&h, &rollout).await.status(),
        RolloutStatus::Succeeded
    );
    assert_eq!(edge2.fakes.running().len(), 1);

    // edge-2 drops off the network; the service moves to edge-1 meanwhile
    // (the `Remove` sent to edge-2 cannot reach it).
    plug.up.store(false, Ordering::SeqCst);
    assert!(h.cp.fleet.disconnect(h.edge2.id));
    eventually("edge-2 to be offline", || async {
        !h.cp.fleet.is_connected(h.edge2.id)
    })
    .await;
    h.place("api", json!("node:edge-1")).await;
    assert_eq!(edge2.fakes.running().len(), 1, "edge-2 still runs it");
    assert!(caches(&edge2, api).await);

    // Back online: the complete snapshot after `Welcome` no longer lists the
    // service, so edge-2 removes its containers and forgets it.
    plug.up.store(true, Ordering::SeqCst);
    eventually("edge-2 to remove the service it lost", || async {
        !caches(&edge2, api).await && edge2.fakes.running().is_empty()
    })
    .await;
    h.app.shutdown().await;
}

/// A node whose session drops between the rollout's online check and the
/// command's send: it looks connected, but nothing is ever sent.
struct NeverSent;

#[async_trait]
impl NodeAgent for NeverSent {
    async fn deploy(&self, _request: DeployRequest) -> Result<Deployment, AgentError> {
        Err(AgentError::Offline("node `edge-1` is offline".to_owned()))
    }
    async fn recover(
        &self,
        deployment: Deployment,
        _definition: ServiceDefinition,
    ) -> Result<Deployment, AgentError> {
        Ok(deployment)
    }
    async fn start(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
    async fn stop(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
    async fn restart(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
    async fn remove(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
    async fn sync_route(&self, _d: ServiceDefinition) -> Result<(), AgentError> {
        Ok(())
    }
}

#[tokio::test]
async fn a_deploy_never_sent_to_its_node_fails_and_releases_the_lock() {
    let h = harness(false).await;
    let _edge2 = h.connect(&h.edge2).await;
    h.app.fleet().insert(DirectoryEntry {
        id: h.edge1.id,
        name: h.edge1.name.clone(),
        local: false,
        agent: Arc::new(NeverSent),
    });
    h.service("api", json!("tags:prod")).await;

    let rollout = h
        .app
        .deploy("shop", "api", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap();
    assert_eq!(
        nodes_of(&rollout),
        [
            ("edge-1".to_owned(), DeploymentStatus::Queued),
            ("edge-2".to_owned(), DeploymentStatus::Queued),
        ]
    );
    let done = finished(&h, &rollout).await;
    assert_eq!(
        nodes_of(&done),
        [
            ("edge-1".to_owned(), DeploymentStatus::Failed),
            ("edge-2".to_owned(), DeploymentStatus::Succeeded),
        ]
    );
    assert_eq!(done.status(), RolloutStatus::Partial);
    let never_sent = &done.deployments[0].deployment;
    assert_eq!(never_sent.error.as_deref(), Some(NODE_OFFLINE));
    assert!(never_sent.finished_at.is_some());
    let events = h.app.deployment_events(never_sent.id).await.unwrap();
    assert_eq!(
        events.iter().map(|e| e.status).collect::<Vec<_>>(),
        [DeploymentStatus::Queued, DeploymentStatus::Failed]
    );
    assert_eq!(events[1].message, "node edge-1 is offline");

    // The node's lock is released: the next rollout is accepted.
    let next = h
        .app
        .deploy("shop", "api", "acme/api:3", DeployTrigger::Manual)
        .await
        .unwrap();
    finished(&h, &next).await;
    h.app.shutdown().await;
}

#[tokio::test]
async fn services_sharing_a_hostname_have_one_placement() {
    let h = harness(true).await;
    save(&h, "web", &["shop.test"], json!("node:main"))
        .await
        .unwrap();
    // Leaving the placement out is the default node, which is `main`.
    save(&h, "api", &["shop.test/api"], Value::Null)
        .await
        .unwrap();

    let elsewhere = json!("node:edge-1");
    let refused = conflict(save(&h, "docs", &["shop.test/docs"], elsewhere.clone()).await);
    assert!(refused.contains("same placement"), "{refused}");
    assert!(refused.contains("`shop/"), "{refused}");
    assert!(h.app.service("shop", "docs").await.is_err(), "not created");
    // Moving a service that shares a host is refused too, and moves nothing.
    conflict(save(&h, "api", &["shop.test/api"], elsewhere.clone()).await);
    let (api, _) = h.app.service("shop", "api").await.unwrap();
    assert_eq!(api.placement, None);

    // Another host does not matter, and detaching the domain allows the move.
    save(&h, "docs", &["docs.test/x"], elsewhere.clone())
        .await
        .unwrap();
    save(&h, "api", &[], elsewhere).await.unwrap();
}

#[tokio::test]
async fn paths_need_an_agent_that_routes_them() {
    let h = harness(false).await;
    let edge = || json!("node:edge-1");
    let deploy = || {
        h.app
            .deploy("shop", "web", "acme/api:2", DeployTrigger::Manual)
    };
    save(&h, "plain", &["plain.test"], edge()).await.unwrap();

    // Offline: accepted, since an old agent would ignore the path.
    save(&h, "web", &["shop.test/web"], edge()).await.unwrap();

    let mut old = ScriptedAgent::connect(&h.network, h.edge1.id, "1.0.0")
        .await
        .unwrap();
    assert!(matches!(
        old.recv().await,
        zefir_agent::wire::ControlMessage::Welcome(_)
    ));
    let refused = conflict(save(&h, "api", &["shop.test/api"], edge()).await);
    assert_eq!(
        refused,
        "the agent of node `edge-1` cannot route domains with a path: update it"
    );
    assert!(h.app.service("shop", "api").await.is_err(), "not created");
    assert_eq!(conflict(deploy().await), refused);
    // Whole hosts go on as before, on the same node and elsewhere.
    save(&h, "plain", &["plain.test", "b.test"], edge())
        .await
        .unwrap();
    save(&h, "arm", &["arm.test/x"], json!("node:edge-2"))
        .await
        .unwrap();

    // Updated: the same requests are accepted, and the node gets the path.
    drop(old);
    let mut new = ScriptedAgent::connect_with(
        &h.network,
        h.edge1.id,
        "1.0.1",
        &[zefir_domain::PATH_ROUTING_CAPABILITY],
    )
    .await
    .unwrap();
    assert!(matches!(
        new.recv().await,
        zefir_agent::wire::ControlMessage::Welcome(_)
    ));
    let zefir_agent::wire::ControlMessage::DesiredSnapshot(snapshot) = new.recv().await else {
        panic!("the desired state follows");
    };
    let domains: BTreeSet<String> = snapshot
        .services
        .iter()
        .flat_map(|s| &s.spec.domains)
        .map(|d| d.route_match().to_string())
        .collect();
    assert!(domains.contains("shop.test/web"), "{domains:?}");
    save(&h, "api", &["shop.test/api"], edge()).await.unwrap();
    deploy().await.unwrap();
    h.app.shutdown().await;
}
