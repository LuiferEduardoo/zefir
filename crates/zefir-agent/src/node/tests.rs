//! [`NodeOps`] tests with in-memory doubles.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::time::Duration;

use zefir_adapters::crypto::{MasterKey, XChaChaCipher};
use zefir_adapters::sqlite::{
    self, Schema, SqliteDeploymentRepository, SqliteInstanceRepository, SqliteReleaseRepository,
    SqliteShedStateRepository,
};
use zefir_domain::backup::{BackupKey, DeleteBackup, StorageTarget};
use zefir_domain::monitor::{MetricSubject, MetricsQuery};
use zefir_domain::naming::ResourceNaming;
use zefir_domain::ports::ManualClock;
use zefir_domain::shedding::ShedPolicy;
use zefir_domain::{
    ImageRef, NodeName, Project, ProjectId, ProjectName, Service, ServiceId, ServiceName, Timestamp,
};

use super::NodeOps;
use crate::shedding::{PolicySource, ShedderPorts};
use crate::testing::{FakeLink, FakeProber, FakeProxy, FakeRuntime, FakeWorkloads, OpLog};
use crate::{
    AgentError, DeployOptions, DeployPorts, Deployer, ServiceDefinition, ServiceManager, Shedder,
};

struct Harness {
    ops: NodeOps,
    manager: ServiceManager,
    agent_db: sqlite::SqlitePool,
    clock: Arc<ManualClock>,
}

async fn harness() -> Harness {
    let log = OpLog::default();
    let runtime = Arc::new(FakeRuntime::new(Arc::clone(&log)));
    let proxy = Arc::new(FakeProxy::new(Arc::clone(&log)));
    let prober = Arc::new(FakeProber::new(Arc::clone(&runtime)));
    let agent_db = sqlite::open_in_memory(Schema::Agent).await.unwrap();
    let cp = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(1_000)));
    let manager = ServiceManager::new(
        runtime,
        proxy,
        Arc::new(SqliteInstanceRepository::new(agent_db.clone())),
        ResourceNaming::default(),
    );
    let deployer = Deployer::new(
        manager.clone(),
        DeployPorts {
            prober,
            cipher: Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
            releases: Arc::new(SqliteReleaseRepository::new(cp.clone())),
            deployments: Arc::new(SqliteDeploymentRepository::new(cp)),
            clock: clock.clone(),
        },
        DeployOptions::default(),
    );
    Harness {
        ops: NodeOps::new(deployer, manager.clone()),
        manager,
        agent_db,
        clock,
    }
}

impl Harness {
    async fn with_shedder(self) -> Self {
        let shedder = Shedder::load(
            self.manager.clone(),
            ShedderPorts {
                workloads: Arc::new(FakeWorkloads::default()),
                link: Arc::new(FakeLink::default()),
                store: Arc::new(SqliteShedStateRepository::new(self.agent_db.clone())),
                clock: self.clock.clone(),
            },
            NodeName::new("local").unwrap(),
            ShedPolicy::default(),
        )
        .await
        .unwrap();
        Self {
            ops: self.ops.clone().with_shedder(Arc::new(shedder)),
            ..self
        }
    }
}

fn definition() -> ServiceDefinition {
    let project = Project::new(
        ProjectId::generate(),
        ProjectName::new("shop").unwrap(),
        Timestamp::EPOCH,
    );
    let service = Service::new(
        ServiceId::generate(),
        project.id,
        ServiceName::new("api").unwrap(),
        ImageRef::new("acme/api:1").unwrap(),
        Timestamp::EPOCH,
    );
    ServiceDefinition::new(project, service)
}

fn assert_unavailable<T: std::fmt::Debug>(result: Result<T, AgentError>, what: &str) {
    match result {
        Err(AgentError::Unavailable(message)) => assert!(message.contains(what), "{message}"),
        other => panic!("expected Unavailable({what}), got {other:?}"),
    }
}

#[tokio::test]
async fn optional_parts_are_unavailable_until_wired() {
    let h = harness().await;
    let query = MetricsQuery {
        subject: MetricSubject::Host,
        from: Timestamp::EPOCH,
        to: Timestamp::from_millis(1_000),
        resolution: None,
    };
    assert_unavailable(h.ops.metrics(query).await, "monitoring");
    assert_unavailable(h.ops.health(), "monitoring");
    assert_unavailable(h.ops.shedding(), "priority shedding");
    assert_unavailable(
        h.ops.set_shed_policy(ShedPolicy::default()).await,
        "priority shedding",
    );
    assert_unavailable(h.ops.reset_shed_policy().await, "priority shedding");
    assert_unavailable(h.ops.release_all_shed().await, "priority shedding");
    assert_unavailable(h.ops.pause_shedding(true).await, "priority shedding");
    let delete = DeleteBackup {
        key: BackupKey::new("a/b.gz").unwrap(),
        target: StorageTarget::Local,
    };
    assert_unavailable(h.ops.delete_backup(delete).await, "backups");
}

#[tokio::test]
async fn overlay_applies_the_shedders_view() {
    let h = harness().await;
    let mut def = definition();
    def.service.shed = true;
    // Without a shedder the Control Plane's flag is kept.
    assert!(h.ops.overlay(def.clone()).service.shed);
    // With one, the agent's view wins: this service is not shed.
    let h = h.with_shedder().await;
    assert!(!h.ops.overlay(def).service.shed);
}

#[tokio::test]
async fn shedding_operations_reach_the_shedder() {
    let h = harness().await.with_shedder().await;
    let status = h.ops.shedding().unwrap();
    assert_eq!(status.source, PolicySource::Config);
    assert!(!status.state.paused);

    assert!(h.ops.pause_shedding(true).await.unwrap().state.paused);
    assert!(!h.ops.pause_shedding(false).await.unwrap().state.paused);

    let policy = ShedPolicy {
        cooldown: Duration::from_mins(10),
        ..ShedPolicy::default()
    };
    let status = h.ops.set_shed_policy(policy).await.unwrap();
    assert_eq!(status.source, PolicySource::Api);
    assert_eq!(status.policy.cooldown, Duration::from_mins(10));
    let status = h.ops.reset_shed_policy().await.unwrap();
    assert_eq!(status.source, PolicySource::Config);
    assert_eq!(status.policy, ShedPolicy::default());
    let status = h.ops.release_all_shed().await.unwrap();
    assert_eq!(status.state.shed, []);
}
