//! Unit tests for the service use cases, with mocked ports.

use std::collections::BTreeMap;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use mockall::Sequence;
use mockall::predicate::eq;
use zefir_domain::naming::{ResourceNaming, labels};
use zefir_domain::ports::{
    ContainerId, ContainerInfo, ContainerSpec, ContainerState, Labels, MockContainerRuntime,
    MockProxyGateway, NetworkSpec, ProxyRoute, RouteId, RouteTarget, Upstream,
};
use zefir_domain::{
    DesiredState, DomainId, EnvKey, Exposure, Hostname, ImageRef, Project, ProjectId, ProjectName,
    SecretRef, SecretValue, Service, ServiceDomain, ServiceId, ServiceName, Timestamp,
};

use super::{AgentError, PullPolicy, ServiceDefinition, ServiceManager};

const API: &str = "zefir-shop--api";
const DB: &str = "zefir-shop--db";
const ROUTE: &str = "zefir-svc-shop--api";

fn project() -> Project {
    Project::new(
        ProjectId::generate(),
        ProjectName::new("shop").unwrap(),
        Timestamp::EPOCH,
    )
}

fn service(project: &Project, name: &str) -> Service {
    Service::new(
        ServiceId::generate(),
        project.id,
        ServiceName::new(name).unwrap(),
        ImageRef::new("traefik/whoami:v1.10").unwrap(),
        Timestamp::EPOCH,
    )
}

fn port(p: u16) -> NonZeroU16 {
    NonZeroU16::new(p).unwrap()
}

/// A public `api` service on port 8080 with one domain.
fn public_api() -> ServiceDefinition {
    let project = project();
    let mut svc = service(&project, "api");
    svc.exposure = Exposure::Public { port: port(8080) };
    let domain = ServiceDomain {
        id: DomainId::generate(),
        service_id: svc.id,
        hostname: Hostname::new("shop.example").unwrap(),
        created_at: Timestamp::EPOCH,
    };
    let mut def = ServiceDefinition::new(project, svc);
    def.domains.push(domain);
    def
}

/// An internal `db` service (expose = false).
fn internal_db() -> ServiceDefinition {
    let project = project();
    let svc = service(&project, "db");
    ServiceDefinition::new(project, svc)
}

fn info(name: &str, state: ContainerState) -> ContainerInfo {
    ContainerInfo {
        id: ContainerId(format!("id-{name}")),
        name: name.to_owned(),
        image: "traefik/whoami:v1.10".into(),
        state,
        labels: Labels::new(),
        networks: vec![],
        addresses: std::collections::BTreeMap::new(),
        exit_code: None,
        restart_count: 0,
    }
}

fn manager(runtime: MockContainerRuntime, proxy: MockProxyGateway) -> ServiceManager {
    ServiceManager::new(
        Arc::new(runtime),
        Arc::new(proxy),
        ResourceNaming::default(),
    )
}

/// Runtime expectations for a create on a node where nothing exists yet. Records
/// every ensured network and the created container spec.
struct Recorded {
    networks: Arc<Mutex<Vec<NetworkSpec>>>,
    spec: Arc<Mutex<Option<ContainerSpec>>>,
}

fn fresh_runtime(container: &str, expect_start: bool) -> (MockContainerRuntime, Recorded) {
    let mut rt = MockContainerRuntime::new();
    let networks = Arc::new(Mutex::new(Vec::new()));
    let spec = Arc::new(Mutex::new(None));
    let n = Arc::clone(&networks);
    rt.expect_ensure_network().returning(move |s| {
        n.lock().unwrap().push(s.clone());
        Ok(())
    });
    rt.expect_image_exists().returning(|_| Ok(true));
    rt.expect_inspect_container()
        .with(eq(container.to_owned()))
        .returning(|_| Ok(None));
    let s = Arc::clone(&spec);
    rt.expect_create_container().times(1).returning(move |c| {
        *s.lock().unwrap() = Some(c.clone());
        Ok(ContainerId("new".into()))
    });
    rt.expect_start_container()
        .with(eq(container.to_owned()))
        .times(usize::from(expect_start))
        .returning(|_| Ok(()));
    (rt, Recorded { networks, spec })
}

fn route_to(upstream: &str, port_number: u16) -> ProxyRoute {
    ProxyRoute {
        id: RouteId::new(ROUTE).unwrap(),
        hosts: vec![Hostname::new("shop.example").unwrap()],
        target: RouteTarget::Upstreams(vec![Upstream::new(upstream, port(port_number))]),
    }
}

fn maintenance() -> ProxyRoute {
    ProxyRoute {
        target: RouteTarget::Maintenance,
        ..route_to(API, 8080)
    }
}

#[tokio::test]
async fn public_service_joins_project_and_edge_networks_and_gets_a_route() {
    let (rt, recorded) = fresh_runtime(API, true);
    let mut proxy = MockProxyGateway::new();
    proxy
        .expect_upsert_route()
        .with(eq(route_to(API, 8080)))
        .times(1)
        .returning(|_| Ok(()));

    manager(rt, proxy)
        .create_service(&public_api())
        .await
        .unwrap();

    let networks = recorded.networks.lock().unwrap();
    let names: Vec<_> = networks.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["zefir-p-shop", "zefir-edge"]);
    assert!(networks.iter().all(|n| !n.internal));

    let spec = recorded.spec.lock().unwrap().clone().unwrap();
    assert_eq!(spec.name, API);
    let attached: Vec<_> = spec.networks.iter().map(|n| n.network.as_str()).collect();
    assert_eq!(attached, ["zefir-p-shop", "zefir-edge"]);
    assert_eq!(spec.networks[0].aliases, ["api"]);
    assert!(
        spec.published_ports.is_empty(),
        "services never publish host ports"
    );
    assert_eq!(
        spec.labels.get(labels::PROJECT).map(String::as_str),
        Some("shop")
    );
    assert_eq!(
        spec.labels.get(labels::SERVICE).map(String::as_str),
        Some("api")
    );
}

#[tokio::test]
async fn internal_service_never_joins_the_edge_network_nor_gets_a_route() {
    let (rt, recorded) = fresh_runtime(DB, true);
    let mut proxy = MockProxyGateway::new();
    proxy.expect_upsert_route().never();
    proxy
        .expect_remove_route()
        .with(eq(RouteId::new("zefir-svc-shop--db").unwrap()))
        .times(1)
        .returning(|_| Ok(()));

    manager(rt, proxy)
        .create_service(&internal_db())
        .await
        .unwrap();

    let networks = recorded.networks.lock().unwrap();
    let names: Vec<_> = networks.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, ["zefir-p-shop"]);
    let spec = recorded.spec.lock().unwrap().clone().unwrap();
    let attached: Vec<_> = spec.networks.iter().map(|n| n.network.as_str()).collect();
    assert_eq!(attached, ["zefir-p-shop"]);
    assert_eq!(spec.published_ports, vec![]);
}

#[tokio::test]
async fn internal_project_network_is_created_internal() {
    let (rt, recorded) = fresh_runtime(DB, true);
    let mut proxy = MockProxyGateway::new();
    proxy.expect_remove_route().returning(|_| Ok(()));
    let mut def = internal_db();
    def.project.internal_network = true;

    manager(rt, proxy).create_service(&def).await.unwrap();

    assert!(recorded.networks.lock().unwrap()[0].internal);
}

#[tokio::test]
async fn invalid_definitions_touch_nothing() {
    // No expectations: any port call panics.
    let mgr = manager(MockContainerRuntime::new(), MockProxyGateway::new());

    let mut internal_with_domain = public_api();
    internal_with_domain.service.exposure = Exposure::Internal;
    assert!(matches!(
        mgr.create_service(&internal_with_domain).await,
        Err(AgentError::Invalid(_))
    ));

    let mut foreign = public_api();
    foreign.service.project_id = ProjectId::generate();
    assert!(matches!(
        mgr.create_service(&foreign).await,
        Err(AgentError::Invalid(_))
    ));

    let mut missing_secret = internal_db();
    missing_secret.service.secrets = vec![SecretRef {
        key: EnvKey::new("DB_PASSWORD").unwrap(),
    }];
    assert!(matches!(
        mgr.create_service(&missing_secret).await,
        Err(AgentError::Invalid(_))
    ));
}

#[tokio::test]
async fn secrets_are_injected_as_environment_variables() {
    let (rt, recorded) = fresh_runtime(DB, true);
    let mut proxy = MockProxyGateway::new();
    proxy.expect_remove_route().returning(|_| Ok(()));
    let key = EnvKey::new("POSTGRES_PASSWORD").unwrap();
    let mut def = internal_db();
    def.service
        .env
        .insert(EnvKey::new("POSTGRES_DB").unwrap(), "shop");
    def.service.secrets = vec![SecretRef { key: key.clone() }];
    def.secrets = BTreeMap::from([(key, SecretValue::new("s3cr3t"))]);

    manager(rt, proxy).create_service(&def).await.unwrap();

    let spec = recorded.spec.lock().unwrap().clone().unwrap();
    let env: Vec<_> = spec.env.iter().map(|(k, v)| (k.as_str(), v)).collect();
    assert_eq!(
        env,
        [("POSTGRES_DB", "shop"), ("POSTGRES_PASSWORD", "s3cr3t")]
    );
    assert!(
        !format!("{spec:?}").contains("s3cr3t"),
        "secrets must not leak through Debug"
    );
}

#[tokio::test]
async fn stopped_or_shed_services_are_created_but_not_started_and_answer_503() {
    for (desired_state, shed) in [
        (DesiredState::Stopped, false),
        (DesiredState::Running, true),
    ] {
        let (rt, _) = fresh_runtime(API, false);
        let mut proxy = MockProxyGateway::new();
        proxy
            .expect_upsert_route()
            .with(eq(maintenance()))
            .times(1)
            .returning(|_| Ok(()));
        let mut def = public_api();
        def.service.desired_state = desired_state;
        def.service.shed = shed;

        manager(rt, proxy).create_service(&def).await.unwrap();
    }
}

#[tokio::test]
async fn pull_policy_decides_whether_to_pull() {
    for (policy, present, expect_pull) in [
        (PullPolicy::IfMissing, false, true),
        (PullPolicy::IfMissing, true, false),
        (PullPolicy::Always, true, true),
        (PullPolicy::Never, false, false),
    ] {
        let mut rt = MockContainerRuntime::new();
        rt.expect_ensure_network().returning(|_| Ok(()));
        rt.expect_image_exists().returning(move |_| Ok(present));
        rt.expect_pull_image()
            .times(usize::from(expect_pull))
            .returning(|_| Ok(()));
        rt.expect_inspect_container().returning(|_| Ok(None));
        rt.expect_create_container()
            .returning(|_| Ok(ContainerId("new".into())));
        rt.expect_start_container().returning(|_| Ok(()));
        let mut proxy = MockProxyGateway::new();
        proxy.expect_remove_route().returning(|_| Ok(()));

        manager(rt, proxy)
            .with_pull_policy(policy)
            .create_service(&internal_db())
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn existing_container_is_replaced_gracefully() {
    let def = public_api();
    let grace = def.service.stop_grace;
    let mut seq = Sequence::new();
    let mut rt = MockContainerRuntime::new();
    rt.expect_ensure_network().returning(|_| Ok(()));
    rt.expect_image_exists().returning(|_| Ok(true));
    rt.expect_inspect_container()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(Some(info(API, ContainerState::Running))));
    rt.expect_stop_container()
        .with(eq(API.to_owned()), eq(grace))
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_, _| Ok(()));
    rt.expect_remove_container()
        .with(eq(API.to_owned()), eq(true))
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_, _| Ok(()));
    rt.expect_create_container()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(ContainerId("new".into())));
    rt.expect_start_container()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(()));
    let mut proxy = MockProxyGateway::new();
    proxy.expect_upsert_route().returning(|_| Ok(()));

    manager(rt, proxy).create_service(&def).await.unwrap();
}

#[tokio::test]
async fn stop_switches_to_maintenance_before_stopping() {
    let mut def = public_api();
    def.service.stop_grace = Duration::from_secs(7);
    let mut seq = Sequence::new();
    let mut proxy = MockProxyGateway::new();
    proxy
        .expect_upsert_route()
        .with(eq(maintenance()))
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(()));
    let mut rt = MockContainerRuntime::new();
    rt.expect_stop_container()
        .with(eq(API.to_owned()), eq(Duration::from_secs(7)))
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_, _| Ok(()));

    manager(rt, proxy).stop_service(&def).await.unwrap();
}

#[tokio::test]
async fn start_runs_the_container_then_routes_traffic() {
    let mut seq = Sequence::new();
    let mut rt = MockContainerRuntime::new();
    rt.expect_inspect_container()
        .returning(|_| Ok(Some(info(API, ContainerState::Exited))));
    rt.expect_start_container()
        .with(eq(API.to_owned()))
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(()));
    let mut proxy = MockProxyGateway::new();
    proxy
        .expect_upsert_route()
        .with(eq(route_to(API, 8080)))
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(()));

    manager(rt, proxy)
        .start_service(&public_api())
        .await
        .unwrap();
}

#[tokio::test]
async fn start_creates_a_missing_container() {
    let (rt, recorded) = fresh_runtime(API, true);
    let mut proxy = MockProxyGateway::new();
    proxy
        .expect_upsert_route()
        .with(eq(route_to(API, 8080)))
        .times(1)
        .returning(|_| Ok(()));
    let mut def = public_api();
    def.service.desired_state = DesiredState::Stopped;

    manager(rt, proxy).start_service(&def).await.unwrap();
    assert!(recorded.spec.lock().unwrap().is_some());
}

#[tokio::test]
async fn restart_keeps_the_route_proxying() {
    let mut seq = Sequence::new();
    let mut rt = MockContainerRuntime::new();
    rt.expect_stop_container()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_, _| Ok(()));
    rt.expect_start_container()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(()));
    let mut proxy = MockProxyGateway::new();
    proxy
        .expect_upsert_route()
        .with(eq(route_to(API, 8080)))
        .times(1)
        .returning(|_| Ok(()));

    manager(rt, proxy)
        .restart_service(&public_api())
        .await
        .unwrap();
}

#[tokio::test]
async fn remove_drops_the_route_then_the_container() {
    let mut seq = Sequence::new();
    let mut proxy = MockProxyGateway::new();
    proxy
        .expect_remove_route()
        .with(eq(RouteId::new(ROUTE).unwrap()))
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(()));
    let mut rt = MockContainerRuntime::new();
    rt.expect_inspect_container()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_| Ok(Some(info(API, ContainerState::Running))));
    rt.expect_stop_container()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_, _| Ok(()));
    rt.expect_remove_container()
        .times(1)
        .in_sequence(&mut seq)
        .returning(|_, _| Ok(()));

    manager(rt, proxy)
        .remove_service(&public_api())
        .await
        .unwrap();
}

#[tokio::test]
async fn public_service_without_domains_has_no_route() {
    let (rt, recorded) = fresh_runtime(API, true);
    let mut proxy = MockProxyGateway::new();
    proxy.expect_upsert_route().never();
    proxy.expect_remove_route().times(1).returning(|_| Ok(()));
    let mut def = public_api();
    def.domains.clear();

    manager(rt, proxy).create_service(&def).await.unwrap();
    // Still on the edge network, ready for domains to be attached later.
    let names: Vec<_> = recorded
        .networks
        .lock()
        .unwrap()
        .iter()
        .map(|n| n.name.clone())
        .collect();
    assert!(names.contains(&"zefir-edge".to_owned()));
}

#[tokio::test]
async fn runtime_failures_are_reported() {
    let mut rt = MockContainerRuntime::new();
    rt.expect_ensure_network().returning(|_| {
        Err(zefir_domain::ports::RuntimeError::Unavailable(
            "down".into(),
        ))
    });
    let err = manager(rt, MockProxyGateway::new())
        .create_service(&internal_db())
        .await
        .unwrap_err();
    assert!(matches!(err, AgentError::Runtime(_)), "{err:?}");
}
