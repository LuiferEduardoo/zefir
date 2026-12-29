//! The Control Plane's fleet: the local node row, deployments recorded on their
//! node, recovery of the local node only and deploy alerts of remote nodes.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;
use tokio_util::sync::CancellationToken;
use tonic::Status;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteAlertChannelRepository, SqliteAlertRepository, SqliteApiTokenRepository,
    SqliteAuditRepository, SqliteDeploymentRepository, SqliteDomainRepository,
    SqliteNodeRepository, SqlitePool, SqliteProjectRepository, SqliteReleaseRepository,
    SqliteSecretRepository, SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_agent::{AgentError, DeployRequest, ServiceDefinition};
use zefir_control::agent::NodeAgent;
use zefir_control::app::{
    AppError, ControlOptions, ControlPlane, LocalAgent, ProjectInput, Repositories,
};
use zefir_control::fleet::{
    Authenticate, DirectoryEntry, FleetConfig, FleetPorts, FleetServer, ProgressPorts, ProgressSink,
};
use zefir_control::monitoring::{HubOptions, HubPorts, MonitoringHub};
use zefir_domain::ports::{
    AlertQuery, DeploymentRepository as _, ManualClock, NodeRepository as _, Notifier, NotifyError,
    ReleaseRepository as _,
};
use zefir_domain::{
    Alert, ChannelConfig, DeployTrigger, Deployment, DeploymentId, DeploymentStatus, ImageRef,
    Node, NodeCertificate, NodeId, NodeName, NodeStatus, NodeTag, Release, ReleaseId, Timestamp,
};

const NOW: i64 = 1_800_000_000_000;

/// Fails every deployment and records what it was asked to do; an `offline`
/// one reports no session.
#[derive(Default)]
struct FakeAgent {
    calls: Mutex<Vec<String>>,
    offline: bool,
}

impl FakeAgent {
    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

#[async_trait]
impl NodeAgent for FakeAgent {
    fn is_connected(&self) -> bool {
        !self.offline
    }
    async fn deploy(&self, request: DeployRequest) -> Result<Deployment, AgentError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("deploy {}", request.deployment.id));
        let mut deployment = request.deployment;
        let at = Timestamp::from_millis(NOW);
        for (status, error) in [
            (DeploymentStatus::Pulling, None),
            (DeploymentStatus::RollingBack, Some("pull failed".into())),
            (DeploymentStatus::Failed, None),
        ] {
            deployment.transition(status, at, error).unwrap();
        }
        Ok(deployment)
    }
    async fn recover(
        &self,
        deployment: Deployment,
        _definition: ServiceDefinition,
    ) -> Result<Deployment, AgentError> {
        self.calls
            .lock()
            .unwrap()
            .push(format!("recover {}", deployment.id));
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

struct NullNotifier;

#[async_trait]
impl Notifier for NullNotifier {
    async fn send(&self, _channel: &ChannelConfig, _alert: &Alert) -> Result<(), NotifyError> {
        Ok(())
    }
}

struct Harness {
    app: Arc<ControlPlane>,
    hub: Arc<MonitoringHub>,
    pool: SqlitePool,
    nodes: Arc<SqliteNodeRepository>,
    deployments: Arc<SqliteDeploymentRepository>,
}

async fn harness() -> Harness {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let nodes = Arc::new(SqliteNodeRepository::new(pool.clone()));
    let deployments = Arc::new(SqliteDeploymentRepository::new(pool.clone()));
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        registries: Arc::new(
            zefir_adapters::sqlite::SqliteRegistryCredentialRepository::new(pool.clone()),
        ),
        releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
        deployments: deployments.clone(),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
        nodes: nodes.clone(),
    };
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let cipher = Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap()));
    let hub = Arc::new(MonitoringHub::new(
        HubPorts {
            alerts: Arc::new(SqliteAlertRepository::new(pool.clone())),
            channels: Arc::new(SqliteAlertChannelRepository::new(pool.clone())),
            cipher: cipher.clone(),
            notifier: Arc::new(NullNotifier),
            clock: clock.clone(),
        },
        HubOptions {
            local_node: Some(NodeName::new("local").unwrap()),
            ..HubOptions::default()
        },
        CancellationToken::new(),
    ));
    let app = Arc::new(
        ControlPlane::new(
            repos,
            cipher,
            Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
            clock,
            ControlOptions::default(),
        )
        .with_monitoring(hub.clone()),
    );
    Harness {
        app,
        hub,
        pool,
        nodes,
        deployments,
    }
}

impl Harness {
    async fn start_local(&self, agent: Arc<FakeAgent>) -> NodeId {
        self.app
            .start_fleet(Some(LocalAgent {
                name: NodeName::new("local").unwrap(),
                agent,
            }))
            .await
            .unwrap()
            .unwrap()
            .node
            .id
    }

    async fn remote_node(&self, name: &str) -> Node {
        let node = Node {
            id: NodeId::generate(),
            name: NodeName::new(name).unwrap(),
            tags: BTreeSet::new(),
            created_at: Timestamp::EPOCH,
        };
        self.nodes.insert(&node).await.unwrap();
        node
    }

    /// Creates `shop/api` and returns the id of a release of it.
    async fn service(&self) -> (zefir_domain::ServiceId, ReleaseId) {
        self.app
            .create_project(ProjectInput {
                name: "shop".to_owned(),
                display_name: None,
                internal_network: false,
            })
            .await
            .unwrap();
        let (service, _) = self
            .app
            .create_service(
                "shop",
                serde_json::from_value(json!({ "name": "api", "image": "acme/api:1" })).unwrap(),
            )
            .await
            .unwrap();
        let release = Release::new(
            ReleaseId::generate(),
            service.id,
            ImageRef::new("acme/api:1").unwrap(),
            Timestamp::EPOCH,
        );
        SqliteReleaseRepository::new(self.pool.clone())
            .insert(&release)
            .await
            .unwrap();
        (service.id, release.id)
    }

    /// Records an interrupted deployment of `shop/api` on `node`.
    async fn interrupted(&self, node: Option<NodeId>) -> DeploymentId {
        let (service, release) = match self.app.service("shop", "api").await {
            Ok((service, _)) => {
                let release = Release::new(
                    ReleaseId::generate(),
                    service.id,
                    ImageRef::new("acme/api:2").unwrap(),
                    Timestamp::EPOCH,
                );
                SqliteReleaseRepository::new(self.pool.clone())
                    .insert(&release)
                    .await
                    .unwrap();
                (service.id, release.id)
            }
            Err(_) => self.service().await,
        };
        let deployment = Deployment {
            id: DeploymentId::generate(),
            service_id: service,
            release_id: release,
            node_id: node,
            rollout_id: None,
            status: DeploymentStatus::Probing,
            trigger: DeployTrigger::Manual,
            started_at: Timestamp::EPOCH,
            finished_at: None,
            error: None,
        };
        self.deployments.insert(&deployment).await.unwrap();
        deployment.id
    }

    async fn alerts(&self) -> usize {
        self.alert_records().await.len()
    }

    async fn alert_records(&self) -> Vec<zefir_domain::AlertRecord> {
        self.hub
            .alerts(AlertQuery {
                limit: 100,
                before: None,
                open_only: false,
            })
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn without_an_agent_no_node_is_registered_and_deploys_answer_503() {
    let h = harness().await;
    assert_eq!(h.app.start_fleet(None).await.unwrap(), None);
    assert!(h.app.fleet().is_empty());
    h.service().await;
    let err = h
        .app
        .deploy("shop", "api", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Unavailable(_)), "{err}");
}

#[tokio::test]
async fn the_local_node_is_a_row_and_the_default_node() {
    let h = harness().await;
    let id = h.start_local(Arc::default()).await;

    let record = h.nodes.get(id).await.unwrap().unwrap();
    assert!(record.local);
    assert_eq!(record.node.name.as_str(), "local");
    assert_eq!(record.status, NodeStatus::Online);
    assert_eq!(record.certificate, None);
    assert_eq!(
        record.agent_version.as_deref(),
        Some(env!("CARGO_PKG_VERSION"))
    );
    let entry = h.app.fleet().default_node().unwrap();
    assert_eq!(entry.id, id);
    assert!(entry.local);

    // A restart finds the same row.
    let again = h.start_local(Arc::default()).await;
    assert_eq!(again, id);
    assert_eq!(h.app.fleet().len(), 1);
}

#[tokio::test]
async fn startup_marks_nodes_left_online_offline() {
    let h = harness().await;
    let edge = h.remote_node("edge-1").await;
    h.nodes
        .record_seen(edge.id, Timestamp::from_millis(1))
        .await
        .unwrap();
    let local = h.start_local(Arc::default()).await;

    assert_eq!(
        h.nodes.get(edge.id).await.unwrap().unwrap().status,
        NodeStatus::Offline
    );
    // The local node is online again once registered.
    assert_eq!(
        h.nodes.get(local).await.unwrap().unwrap().status,
        NodeStatus::Online
    );
}

#[tokio::test]
async fn the_local_node_name_must_not_belong_to_an_enrolled_node() {
    let h = harness().await;
    h.remote_node("local").await;
    let err = h
        .app
        .start_fleet(Some(LocalAgent {
            name: NodeName::new("local").unwrap(),
            agent: Arc::new(FakeAgent::default()),
        }))
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Conflict(_)), "{err}");
    assert!(h.app.fleet().is_empty());
}

#[tokio::test]
async fn deployments_are_recorded_on_the_local_node() {
    let h = harness().await;
    let agent = Arc::new(FakeAgent::default());
    let local = h.start_local(agent.clone()).await;
    h.service().await;

    let queued = h
        .app
        .deploy("shop", "api", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap()
        .first()
        .cloned()
        .unwrap();
    assert_eq!(queued.node_id, Some(local));
    h.app.shutdown().await;
    let (stored, _) = h.app.deployment(queued.id).await.unwrap();
    assert_eq!(stored.node_id, Some(local));
    assert_eq!(agent.calls(), [format!("deploy {}", queued.id)]);
    // The local node's failure is alerted from the deploy's outcome, as before.
    assert_eq!(h.alerts().await, 1);
}

#[tokio::test]
async fn deployments_recorded_before_the_fleet_are_adopted_by_the_local_node() {
    let h = harness().await;
    let old = h.interrupted(None).await;
    let local = h.start_local(Arc::default()).await;
    let (stored, _) = h.app.deployment(old).await.unwrap();
    assert_eq!(stored.node_id, Some(local));
}

#[tokio::test]
async fn recovery_only_touches_the_local_node() {
    let h = harness().await;
    let edge = h.remote_node("edge-1").await;
    let remote = h.interrupted(Some(edge.id)).await;
    // The local node adopts this one at startup.
    let old = h.interrupted(None).await;
    let agent = Arc::new(FakeAgent::default());
    h.start_local(agent.clone()).await;

    assert_eq!(h.app.recover().await.unwrap(), 1);
    assert_eq!(agent.calls(), [format!("recover {old}")]);
    // The remote node recovers its own and reports it through its outbox.
    let (stored, _) = h.app.deployment(remote).await.unwrap();
    assert_eq!(stored.status, DeploymentStatus::Probing);
}

#[tokio::test]
async fn recovery_without_a_local_node_does_nothing() {
    let h = harness().await;
    let edge = h.remote_node("edge-1").await;
    h.interrupted(Some(edge.id)).await;
    let agent = Arc::new(FakeAgent::default());
    h.app.fleet().insert(DirectoryEntry {
        id: edge.id,
        name: edge.name.clone(),
        local: false,
        agent: agent.clone(),
    });
    assert_eq!(h.app.recover().await.unwrap(), 0);
    assert_eq!(agent.calls(), Vec::<String>::new());
}

#[tokio::test]
async fn a_remote_nodes_failed_deploy_is_alerted_by_the_progress_sink_only() {
    let h = harness().await;
    h.app.start_fleet(None).await.unwrap();
    let edge = h.remote_node("edge-1").await;
    let agent = Arc::new(FakeAgent::default());
    h.app.fleet().insert(DirectoryEntry {
        id: edge.id,
        name: edge.name.clone(),
        local: false,
        agent: agent.clone(),
    });
    h.service().await;

    // The only node is the default one.
    let queued = h
        .app
        .deploy("shop", "api", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap()
        .first()
        .cloned()
        .unwrap();
    assert_eq!(queued.node_id, Some(edge.id));
    h.app.shutdown().await;
    assert_eq!(agent.calls(), [format!("deploy {}", queued.id)]);
    // The failure comes back as the deploy's return value too; the snapshot
    // the node sends through its outbox raises the alert instead.
    assert_eq!(h.alerts().await, 0);
}

#[tokio::test]
async fn several_remote_nodes_and_no_local_one_need_a_node() {
    let h = harness().await;
    for name in ["edge-1", "edge-2"] {
        let node = h.remote_node(name).await;
        h.app.fleet().insert(DirectoryEntry {
            id: node.id,
            name: node.name,
            local: false,
            agent: Arc::new(FakeAgent::default()),
        });
    }
    h.service().await;
    let err = h
        .app
        .deploy("shop", "api", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Conflict(_)), "{err}");
}

/// Refuses every stream: the startup tests never serve one.
struct NoAuthentication;

#[async_trait]
impl Authenticate for NoAuthentication {
    async fn authenticate(&self, _extensions: &tonic::Extensions) -> Result<NodeId, Status> {
        Err(Status::unauthenticated("not served"))
    }
}

impl Harness {
    fn fleet_server(&self) -> FleetServer {
        let services = Arc::new(SqliteServiceRepository::new(self.pool.clone()));
        let projects = Arc::new(SqliteProjectRepository::new(self.pool.clone()));
        FleetServer::new(
            FleetPorts {
                authenticator: Arc::new(NoAuthentication),
                nodes: self.nodes.clone(),
                monitoring: self.hub.clone(),
                progress: ProgressSink::new(
                    ProgressPorts {
                        deployments: self.deployments.clone(),
                        releases: Arc::new(SqliteReleaseRepository::new(self.pool.clone())),
                        services,
                        projects,
                    },
                    None,
                ),
                backups: None,
                desired: None,
                cipher: Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
                clock: Arc::new(ManualClock::new(Timestamp::from_millis(NOW))),
            },
            FleetConfig::default(),
        )
    }
}

fn certificate(fingerprint: &str, not_after: i64) -> NodeCertificate {
    NodeCertificate {
        fingerprint: fingerprint.to_owned(),
        not_after: Timestamp::from_millis(not_after),
    }
}

#[tokio::test]
async fn operators_register_remote_nodes_by_certificate() {
    let h = harness().await;
    let tags: BTreeSet<NodeTag> = [NodeTag::new("prod").unwrap()].into();
    let node = h
        .app
        .add_node(
            NodeName::new("edge-1").unwrap(),
            tags.clone(),
            certificate("aa", NOW + 1),
        )
        .await
        .unwrap();
    let record = h.nodes.get(node.id).await.unwrap().unwrap();
    assert_eq!(record.node.tags, tags);
    assert_eq!(record.node.created_at, Timestamp::from_millis(NOW));
    assert_eq!(record.status, NodeStatus::Pending);
    assert!(!record.local);
    assert_eq!(record.certificate, Some(certificate("aa", NOW + 1)));
    assert_eq!(
        h.app.fleet().len(),
        0,
        "nodes join the fleet when the Control Plane starts"
    );

    for (name, fingerprint) in [("edge-1", "bb"), ("edge-2", "aa")] {
        let err = h
            .app
            .add_node(
                NodeName::new(name).unwrap(),
                BTreeSet::new(),
                certificate(fingerprint, NOW + 1),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::Conflict(_)), "{name}: {err}");
    }
    let err = h
        .app
        .add_node(
            NodeName::new("edge-3").unwrap(),
            BTreeSet::new(),
            certificate("cc", NOW),
        )
        .await
        .unwrap_err();
    assert!(matches!(err, AppError::Invalid(_)), "expired: {err}");
}

#[tokio::test]
async fn remote_nodes_join_the_fleet_at_startup_unless_revoked() {
    let h = harness().await;
    let local = h.start_local(Arc::new(FakeAgent::default())).await;
    let edge = h.remote_node("edge-1").await;
    let revoked = h.remote_node("edge-2").await;
    sqlx::query("UPDATE nodes SET status = 'revoked' WHERE id = ?")
        .bind(revoked.id.to_string())
        .execute(&h.pool)
        .await
        .unwrap();

    let server = Arc::new(h.fleet_server());
    assert_eq!(h.app.attach_remote_nodes(&server).await.unwrap(), 1);
    let entries = h.app.fleet().list();
    let ids: Vec<_> = entries.iter().map(|e| (e.id, e.local)).collect();
    assert_eq!(ids, [(edge.id, false), (local, true)]);
    // The local node stays the default; the remote one is reached through its
    // session, offline until its agent connects.
    let entry = h.app.fleet().get(edge.id).unwrap();
    let err = entry.agent.shedding().await.unwrap_err();
    assert_eq!(err.to_string(), "node `edge-1` is offline");
}

#[tokio::test]
async fn deploy_failures_are_alerted_once_per_node_naming_it() {
    let h = harness().await;
    let local_agent = Arc::new(FakeAgent::default());
    h.start_local(local_agent.clone()).await;
    let edge = h.remote_node("edge-1").await;
    let edge_agent = Arc::new(FakeAgent {
        offline: true,
        ..FakeAgent::default()
    });
    h.app.fleet().insert(DirectoryEntry {
        id: edge.id,
        name: edge.name.clone(),
        local: false,
        agent: edge_agent.clone(),
    });
    h.service().await;
    for node in ["local", "edge-1"] {
        h.app
            .set_node_tags(node, &["prod".to_owned()])
            .await
            .unwrap();
    }
    h.app
        .update_service(
            "shop",
            "api",
            serde_json::from_value(json!({ "image": "acme/api:1", "placement": "tags:prod" }))
                .unwrap(),
        )
        .await
        .unwrap();

    let rollout = h
        .app
        .deploy("shop", "api", "acme/api:2", DeployTrigger::Manual)
        .await
        .unwrap();
    h.app.shutdown().await;
    let offline = &rollout.deployments[0];
    assert_eq!(offline.node, Some(edge.name.clone()));
    assert_eq!(offline.deployment.error.as_deref(), Some("node offline"));
    // The offline node is never asked; the local one runs (and fails).
    assert_eq!(edge_agent.calls(), Vec::<String>::new());
    assert_eq!(
        local_agent.calls(),
        [format!("deploy {}", rollout.deployments[1].deployment.id)]
    );

    let mut alerted: Vec<_> = h
        .alert_records()
        .await
        .into_iter()
        .map(|record| {
            (
                record.alert.node.map(|node| node.to_string()),
                record.alert.title,
            )
        })
        .collect();
    alerted.sort();
    assert_eq!(
        alerted,
        [
            (
                Some("edge-1".to_owned()),
                "Deployment of shop/api on edge-1 failed".to_owned()
            ),
            (
                Some("local".to_owned()),
                "Deployment of shop/api on local failed".to_owned()
            ),
        ]
    );
}
