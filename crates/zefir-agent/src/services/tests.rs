//! Unit tests for the service use cases, with in-memory doubles.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::num::NonZeroU16;
use std::sync::Arc;
use std::time::Duration;

use futures_util::TryStreamExt as _;
use zefir_adapters::sqlite::{self, Schema, SqliteInstanceRepository};
use zefir_domain::naming::{ResourceNaming, labels};
use zefir_domain::ports::{
    ContainerSpec, ContainerState, InstanceRepository, Labels, LogLine, LogOptions, LogStream,
    NetworkAttachment, RestartPolicy, RouteTarget, Upstream,
};
use zefir_domain::{
    DesiredState, DomainId, EnvVars, Exposure, Hostname, ImageRef, Project, ProjectId, ProjectName,
    ReleaseId, Service, ServiceDomain, ServiceId, ServiceInstance, ServiceName, Timestamp,
};

use super::ServiceManager;
use crate::testing::{FakeProxy, FakeRuntime, OpLog};
use crate::{AgentError, ServiceDefinition};

const LIVE: &str = "zefir-shop--api-0000000001";
const ROUTE: &str = "zefir-svc-shop--api";

struct Harness {
    ops: OpLog,
    runtime: Arc<FakeRuntime>,
    proxy: Arc<FakeProxy>,
    instances: Arc<SqliteInstanceRepository>,
    manager: ServiceManager,
}

async fn harness() -> Harness {
    let ops = OpLog::default();
    let runtime = Arc::new(FakeRuntime::new(Arc::clone(&ops)));
    let proxy = Arc::new(FakeProxy::new(Arc::clone(&ops)));
    let pool = sqlite::open_in_memory(Schema::Agent).await.unwrap();
    let instances = Arc::new(SqliteInstanceRepository::new(pool));
    let manager = ServiceManager::new(
        runtime.clone(),
        proxy.clone(),
        instances.clone(),
        ResourceNaming::default(),
    );
    Harness {
        ops,
        runtime,
        proxy,
        instances,
        manager,
    }
}

fn public_api() -> ServiceDefinition {
    let project = Project::new(
        ProjectId::generate(),
        ProjectName::new("shop").unwrap(),
        Timestamp::EPOCH,
    );
    let mut service = Service::new(
        ServiceId::generate(),
        project.id,
        ServiceName::new("api").unwrap(),
        ImageRef::new("acme/api:1").unwrap(),
        Timestamp::EPOCH,
    );
    service.exposure = Exposure::Public {
        port: NonZeroU16::new(8080).unwrap(),
    };
    service.stop_grace = Duration::from_secs(7);
    let domain = ServiceDomain {
        id: DomainId::generate(),
        service_id: service.id,
        hostname: Hostname::new("shop.example").unwrap(),
        path: None,
        created_at: Timestamp::EPOCH,
    };
    let mut def = ServiceDefinition::new(project, service);
    def.domains.push(domain);
    def
}

fn spec(name: &str, def: &ServiceDefinition) -> ContainerSpec {
    ContainerSpec {
        name: name.to_owned(),
        image: def.service.image.clone(),
        cmd: None,
        env: EnvVars::new(),
        labels: Labels::from([(labels::SERVICE_ID.to_owned(), def.service.id.to_string())]),
        networks: vec![NetworkAttachment {
            network: "zefir-p-shop".into(),
            aliases: vec![],
        }],
        published_ports: vec![],
        mounts: vec![],
        volumes: vec![],
        restart_policy: RestartPolicy::UnlessStopped,
        stop_grace: def.service.stop_grace,
        memory_limit_bytes: None,
    }
}

impl Harness {
    /// Pretends `def` was deployed: a live container and its instance record.
    async fn deployed(&self, def: &ServiceDefinition) {
        self.runtime
            .insert(spec(LIVE, def), ContainerState::Running);
        self.instances
            .put(&ServiceInstance {
                service_id: def.service.id,
                container: LIVE.into(),
                release_id: ReleaseId::generate(),
                image: def.service.image.clone(),
                updated_at: Timestamp::EPOCH,
            })
            .await
            .unwrap();
    }

    fn ops(&self) -> Vec<String> {
        std::mem::take(&mut *self.ops.lock().unwrap())
    }

    fn target(&self) -> Option<RouteTarget> {
        self.proxy.route(ROUTE).map(|r| r.target)
    }
}

fn to_live() -> RouteTarget {
    RouteTarget::Upstreams(vec![Upstream::new(LIVE, NonZeroU16::new(8080).unwrap())])
}

#[tokio::test]
async fn operations_need_a_deployed_service() {
    let h = harness().await;
    let def = public_api();
    for result in [
        h.manager.start_service(&def).await,
        h.manager.stop_service(&def).await,
        h.manager.restart_service(&def).await,
    ] {
        assert!(
            matches!(result, Err(AgentError::NotDeployed(_))),
            "{result:?}"
        );
    }
    assert!(h.manager.status(&def).await.unwrap().is_none());
    assert_eq!(h.ops(), Vec::<String>::new());
}

#[tokio::test]
async fn logs_come_from_the_live_container() {
    let h = harness().await;
    let def = public_api();
    let err = h
        .manager
        .logs(&def, LogOptions::default())
        .await
        .err()
        .unwrap();
    assert!(matches!(err, AgentError::NotDeployed(_)), "{err:?}");

    h.deployed(&def).await;
    let line = |n: i64| LogLine {
        stream: if n % 2 == 0 {
            LogStream::Stdout
        } else {
            LogStream::Stderr
        },
        message: format!("line {n}"),
        at: Some(Timestamp::from_millis(n)),
    };
    h.runtime
        .state
        .lock()
        .unwrap()
        .logs
        .insert(LIVE.to_owned(), (1..=3).map(line).collect());
    let lines: Vec<LogLine> = h
        .manager
        .logs(
            &def,
            LogOptions {
                tail: Some(2),
                ..LogOptions::default()
            },
        )
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert_eq!(lines, [line(2), line(3)]);
}

#[tokio::test]
async fn stop_switches_to_maintenance_before_stopping() {
    let h = harness().await;
    let def = public_api();
    h.deployed(&def).await;
    h.manager.stop_service(&def).await.unwrap();
    assert_eq!(
        h.ops(),
        ["route maintenance", &format!("stop {LIVE} grace=7s")]
    );
    assert_eq!(h.target(), Some(RouteTarget::Maintenance));
    assert_eq!(
        h.manager.status(&def).await.unwrap().unwrap().state,
        ContainerState::Exited
    );
}

#[tokio::test]
async fn start_runs_the_container_then_routes_traffic() {
    let h = harness().await;
    let def = public_api();
    h.deployed(&def).await;
    h.manager.stop_service(&def).await.unwrap();
    h.ops();
    h.manager.start_service(&def).await.unwrap();
    assert_eq!(
        h.ops(),
        [format!("start {LIVE}"), format!("route {LIVE}:8080")]
    );
    assert_eq!(h.target(), Some(to_live()));
}

#[tokio::test]
async fn restart_keeps_the_route_proxying() {
    let h = harness().await;
    let def = public_api();
    h.deployed(&def).await;
    h.manager.restart_service(&def).await.unwrap();
    assert_eq!(
        h.ops(),
        [
            format!("stop {LIVE} grace=7s"),
            format!("start {LIVE}"),
            format!("route {LIVE}:8080")
        ]
    );
}

#[tokio::test]
async fn sync_route_follows_desired_state_and_exposure() {
    let h = harness().await;
    let mut def = public_api();

    // Not deployed yet: the domain answers 503.
    h.manager.sync_route(&def).await.unwrap();
    assert_eq!(h.target(), Some(RouteTarget::Maintenance));

    h.deployed(&def).await;
    h.manager.sync_route(&def).await.unwrap();
    assert_eq!(h.target(), Some(to_live()));

    def.service.desired_state = DesiredState::Stopped;
    h.manager.sync_route(&def).await.unwrap();
    assert_eq!(h.target(), Some(RouteTarget::Maintenance));

    def.service.desired_state = DesiredState::Running;
    def.service.shed = true;
    h.manager.sync_route(&def).await.unwrap();
    assert_eq!(h.target(), Some(RouteTarget::Maintenance));

    // Without domains (or when internal) there is no route at all.
    def.service.shed = false;
    def.domains.clear();
    h.manager.sync_route(&def).await.unwrap();
    assert_eq!(h.target(), None);
}

#[tokio::test]
async fn remove_drops_the_route_every_container_and_the_instance() {
    let h = harness().await;
    let def = public_api();
    h.deployed(&def).await;
    h.manager.sync_route(&def).await.unwrap();
    h.runtime.insert(
        spec("zefir-shop--api-orphan0001", &def),
        ContainerState::Created,
    );
    h.ops();

    h.manager.remove_service(&def).await.unwrap();

    let ops = h.ops();
    assert_eq!(ops[0], format!("unroute {ROUTE}"), "{ops:#?}");
    assert_eq!(h.runtime.names(), Vec::<String>::new());
    assert_eq!(h.instances.get(def.service.id).await.unwrap(), None);
}

fn network_names(h: &Harness) -> Vec<String> {
    h.runtime
        .state
        .lock()
        .unwrap()
        .networks
        .iter()
        .map(|n| n.name.clone())
        .collect()
}

/// A second service of the same project as `def`.
fn sibling(def: &ServiceDefinition) -> ServiceDefinition {
    let mut other = def.clone();
    other.service.id = ServiceId::generate();
    other.service.name = ServiceName::new("worker").unwrap();
    other.service.exposure = Exposure::Internal;
    other.domains.clear();
    other
}

#[tokio::test]
async fn removing_the_last_service_of_a_project_removes_its_network() {
    let h = harness().await;
    let def = public_api();
    let worker = sibling(&def);
    h.manager.ensure_networks(&def).await.unwrap();
    h.deployed(&def).await;
    h.runtime.insert(
        spec("zefir-shop--worker-0000000001", &worker),
        ContainerState::Exited,
    );

    // A stopped container of another service still uses the network.
    h.manager.remove_service(&def).await.unwrap();
    assert_eq!(network_names(&h), ["zefir-p-shop", "zefir-edge"]);

    h.manager.remove_service(&worker).await.unwrap();
    assert_eq!(
        network_names(&h),
        ["zefir-edge"],
        "the edge network is shared by every project"
    );
    assert!(h.ops().contains(&"remove-network zefir-p-shop".to_owned()));

    // Idempotent: removing again succeeds and touches nothing.
    h.manager.remove_service(&worker).await.unwrap();
    assert_eq!(network_names(&h), ["zefir-edge"]);
}

#[tokio::test]
async fn the_project_network_is_kept_while_a_deployment_into_the_project_runs() {
    let h = harness().await;
    let def = public_api();
    let worker = sibling(&def);
    h.manager.ensure_networks(&def).await.unwrap();
    h.deployed(&def).await;

    let deploying = h.manager.begin_deploy(&worker);
    h.manager.remove_service(&def).await.unwrap();
    assert!(network_names(&h).contains(&"zefir-p-shop".to_owned()));
    drop(deploying);

    // Another project's deployment does not hold this project's network.
    let mut other = public_api();
    other.project.name = ProjectName::new("blog").unwrap();
    let _other = h.manager.begin_deploy(&other);
    h.manager.remove_service(&def).await.unwrap();
    assert!(!network_names(&h).contains(&"zefir-p-shop".to_owned()));
}

#[tokio::test]
async fn internal_project_network_is_created_internal() {
    let h = harness().await;
    let mut def = public_api();
    def.project.internal_network = true;
    h.manager.ensure_networks(&def).await.unwrap();
    let networks = h.runtime.state.lock().unwrap().networks.clone();
    assert_eq!(networks.len(), 2);
    assert!(networks[0].internal, "project network has no egress");
    assert!(!networks[1].internal, "edge network keeps egress");

    let h = harness().await;
    def.service.exposure = Exposure::Internal;
    def.domains.clear();
    h.manager.ensure_networks(&def).await.unwrap();
    let names: Vec<_> = h
        .runtime
        .state
        .lock()
        .unwrap()
        .networks
        .iter()
        .map(|n| n.name.clone())
        .collect();
    assert_eq!(
        names,
        ["zefir-p-shop"],
        "internal services never join the edge"
    );
}
