//! Unit tests of the route keeper, with in-memory doubles and paused time.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::num::NonZeroU16;
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use zefir_domain::naming::ResourceNaming;
use zefir_domain::ports::{
    InstanceRepository, ProxyGateway, ProxyRoute, RepositoryError, RouteId, RouteTarget, Upstream,
};
use zefir_domain::routing::RouteRepair;
use zefir_domain::{
    DesiredState, DomainId, Exposure, Hostname, ImageRef, Project, ProjectId, ProjectName,
    ReleaseId, Service, ServiceDomain, ServiceId, ServiceInstance, ServiceName, Timestamp,
};

use super::*;
use crate::testing::{FakeProxy, FakeRuntime, FakeWorkloads, OpLog};

/// Live instances in memory (no database: the loop test runs in paused time).
#[derive(Default)]
struct Instances(Mutex<HashMap<ServiceId, ServiceInstance>>);

#[async_trait]
impl InstanceRepository for Instances {
    async fn get(&self, service: ServiceId) -> Result<Option<ServiceInstance>, RepositoryError> {
        Ok(self.0.lock().unwrap().get(&service).cloned())
    }
    async fn put(&self, instance: &ServiceInstance) -> Result<(), RepositoryError> {
        self.0
            .lock()
            .unwrap()
            .insert(instance.service_id, instance.clone());
        Ok(())
    }
    async fn delete(&self, service: ServiceId) -> Result<(), RepositoryError> {
        self.0.lock().unwrap().remove(&service);
        Ok(())
    }
    async fn list(&self) -> Result<Vec<ServiceInstance>, RepositoryError> {
        Ok(self.0.lock().unwrap().values().cloned().collect())
    }
}

struct Harness {
    proxy: Arc<FakeProxy>,
    instances: Arc<Instances>,
    manager: ServiceManager,
    workloads: Arc<FakeWorkloads>,
    keeper: Arc<RouteKeeper>,
}

fn harness() -> Harness {
    let ops = OpLog::default();
    let runtime = Arc::new(FakeRuntime::new(Arc::clone(&ops)));
    let proxy = Arc::new(FakeProxy::new(ops));
    let instances = Arc::new(Instances::default());
    let manager = ServiceManager::new(
        runtime,
        proxy.clone(),
        instances.clone(),
        ResourceNaming::default(),
    );
    let workloads = Arc::new(FakeWorkloads::default());
    let keeper = Arc::new(RouteKeeper::new(manager.clone(), workloads.clone()));
    Harness {
        proxy,
        instances,
        manager,
        workloads,
        keeper,
    }
}

fn project() -> Project {
    Project::new(
        ProjectId::generate(),
        ProjectName::new("shop").unwrap(),
        Timestamp::EPOCH,
    )
}

/// A public service `name` of `project` on `<name>.example.com`.
fn public(project: &Project, name: &str) -> ServiceDefinition {
    let mut service = Service::new(
        ServiceId::generate(),
        project.id,
        ServiceName::new(name).unwrap(),
        ImageRef::new("acme/app:1").unwrap(),
        Timestamp::EPOCH,
    );
    service.exposure = Exposure::Public {
        port: NonZeroU16::new(8080).unwrap(),
    };
    let mut def = ServiceDefinition::new(project.clone(), service);
    def.domains.push(ServiceDomain {
        id: DomainId::generate(),
        service_id: def.service.id,
        hostname: Hostname::new(format!("{name}.example.com")).unwrap(),
        path: None,
        created_at: Timestamp::EPOCH,
    });
    def
}

fn route_id(name: &str) -> RouteId {
    RouteId::new(format!("zefir-svc-shop--{name}")).unwrap()
}

fn to(container: &str) -> RouteTarget {
    RouteTarget::Upstreams(vec![Upstream::new(
        container,
        NonZeroU16::new(8080).unwrap(),
    )])
}

impl Harness {
    fn serve(&self, defs: &[ServiceDefinition]) {
        *self.workloads.0.lock().unwrap() = defs.to_vec();
    }

    /// Records `container` as the live instance of `def`.
    async fn live(&self, def: &ServiceDefinition, container: &str) {
        self.instances
            .put(&ServiceInstance {
                service_id: def.service.id,
                container: container.into(),
                release_id: ReleaseId::generate(),
                image: def.service.image.clone(),
                updated_at: Timestamp::EPOCH,
            })
            .await
            .unwrap();
    }

    fn target(&self, name: &str) -> Option<RouteTarget> {
        self.proxy.route(route_id(name).as_str()).map(|r| r.target)
    }

    /// Caddy restarted without its configuration.
    fn wipe(&self) {
        self.proxy.routes.lock().unwrap().clear();
    }
}

#[tokio::test]
async fn an_empty_proxy_gets_every_route_back_as_the_agent_sees_it() {
    let h = harness();
    let shop = project();
    let api = public(&shop, "api");
    let mut stopped = public(&shop, "admin");
    stopped.service.desired_state = DesiredState::Stopped;
    let mut shed = public(&shop, "batch");
    shed.service.shed = true;
    let never_deployed = public(&shop, "beta");
    h.live(&api, "zefir-shop--api-green").await;
    h.live(&stopped, "zefir-shop--admin-1").await;
    h.live(&shed, "zefir-shop--batch-1").await;
    h.serve(&[api.clone(), stopped, shed, never_deployed]);

    let check = h.keeper.check().await.unwrap();
    assert_eq!(check.repaired.len(), 4, "{check:?}");
    assert!(check.skipped.is_empty() && check.failed.is_empty());
    assert_eq!(h.target("api"), Some(to("zefir-shop--api-green")));
    assert_eq!(h.target("admin"), Some(RouteTarget::Maintenance));
    assert_eq!(h.target("batch"), Some(RouteTarget::Maintenance));
    assert_eq!(h.target("beta"), Some(RouteTarget::Maintenance));

    // The routes match: nothing is written.
    assert_eq!(h.keeper.check().await.unwrap(), RouteCheck::default());

    h.wipe();
    let check = h.keeper.check().await.unwrap();
    assert_eq!(check.repaired.len(), 4);
    assert!(
        check
            .repaired
            .iter()
            .all(|r| matches!(r, RouteRepair::Create(_)))
    );
    assert_eq!(h.target("api"), Some(to("zefir-shop--api-green")));
}

#[tokio::test]
async fn a_route_to_the_wrong_colour_or_hosts_is_replaced() {
    let h = harness();
    let api = public(&project(), "api");
    h.live(&api, "zefir-shop--api-green").await;
    h.serve(std::slice::from_ref(&api));
    h.manager.sync_route(&api).await.unwrap();
    let id = route_id("api");

    // Someone pointed it at the previous colour.
    h.proxy
        .upsert_route(&ProxyRoute::new(
            id.clone(),
            [Hostname::new("api.example.com").unwrap()],
            to("zefir-shop--api-blue"),
        ))
        .await
        .unwrap();
    let check = h.keeper.check().await.unwrap();
    assert!(matches!(
        check.repaired.as_slice(),
        [RouteRepair::Replace(_)]
    ));
    assert_eq!(h.target("api"), Some(to("zefir-shop--api-green")));

    // Or added a host.
    h.proxy
        .routes
        .lock()
        .unwrap()
        .get_mut(&id)
        .unwrap()
        .matches
        .push(Hostname::new("old.example.com").unwrap().into());
    h.keeper.check().await.unwrap();
    assert_eq!(
        h.proxy.route(id.as_str()).unwrap().matches,
        [Hostname::new("api.example.com").unwrap().into()]
    );
}

#[tokio::test]
async fn a_service_without_a_route_loses_a_stale_one() {
    let h = harness();
    let mut api = public(&project(), "api");
    h.live(&api, "zefir-shop--api-1").await;
    h.manager.sync_route(&api).await.unwrap();
    // Its domains went away while the agent could not write the route.
    api.domains.clear();
    h.serve(&[api]);

    let check = h.keeper.check().await.unwrap();
    assert_eq!(check.repaired, [RouteRepair::Remove(route_id("api"))]);
    assert_eq!(h.target("api"), None);
}

#[tokio::test]
async fn routes_of_unknown_services_are_left_alone() {
    let h = harness();
    let orphan = ProxyRoute::new(
        route_id("gone"),
        [Hostname::new("gone.example.com").unwrap()],
        to("zefir-shop--gone-1"),
    );
    let dashboard = ProxyRoute::new(
        RouteId::new("zefir-dashboard").unwrap(),
        [Hostname::new("zefir.example.com").unwrap()],
        to("control"),
    );
    h.proxy.upsert_route(&orphan).await.unwrap();
    h.proxy.upsert_route(&dashboard).await.unwrap();
    let api = public(&project(), "api");
    h.serve(std::slice::from_ref(&api));

    let check = h.keeper.check().await.unwrap();
    assert_eq!(check.repaired.len(), 1, "only the api route is created");
    assert_eq!(h.proxy.route("zefir-svc-shop--gone"), Some(orphan));
    assert_eq!(h.proxy.route("zefir-dashboard"), Some(dashboard));
}

#[tokio::test]
async fn services_being_deployed_are_skipped_until_the_next_check() {
    let h = harness();
    let api = public(&project(), "api");
    h.live(&api, "zefir-shop--api-1").await;
    h.serve(std::slice::from_ref(&api));

    let deploying = h.manager.begin_deploy(&api);
    let check = h.keeper.check().await.unwrap();
    assert_eq!(check.skipped, [route_id("api")]);
    assert_eq!(check.repaired, [] as [RouteRepair; 0]);
    assert_eq!(h.target("api"), None, "the deployment owns the route");

    drop(deploying);
    let check = h.keeper.check().await.unwrap();
    assert_eq!(check.repaired.len(), 1);
    assert_eq!(h.target("api"), Some(to("zefir-shop--api-1")));
}

/// Workloads whose listing races with an operator: the service is stopped
/// (its route goes to maintenance) right after the keeper took its snapshot.
struct RacingWorkloads {
    manager: ServiceManager,
    def: ServiceDefinition,
    raced: Mutex<bool>,
}

#[async_trait]
impl WorkloadSource for RacingWorkloads {
    async fn services(&self) -> Result<Vec<ServiceDefinition>, AgentError> {
        let first = !std::mem::replace(&mut *self.raced.lock().unwrap(), true);
        if first {
            let mut stopped = self.def.clone();
            stopped.service.desired_state = DesiredState::Stopped;
            self.manager.sync_route(&stopped).await?;
        }
        // The listing was read before the stop: it still says running.
        Ok(vec![self.def.clone()])
    }
}

#[tokio::test]
async fn a_route_written_during_the_check_is_not_overwritten() {
    let h = harness();
    let api = public(&project(), "api");
    h.live(&api, "zefir-shop--api-1").await;
    let keeper = RouteKeeper::new(
        h.manager.clone(),
        Arc::new(RacingWorkloads {
            manager: h.manager.clone(),
            def: api,
            raced: Mutex::new(false),
        }),
    );

    let check = keeper.check().await.unwrap();
    assert_eq!(check.skipped, [route_id("api")], "{check:?}");
    assert_eq!(
        h.target("api"),
        Some(RouteTarget::Maintenance),
        "the stop wins"
    );

    // The next check plans from fresh state (here, the stale listing again).
    let check = keeper.check().await.unwrap();
    assert_eq!(check.repaired.len(), 1);
}

#[tokio::test]
async fn a_repair_is_dropped_when_a_deployment_starts_after_planning() {
    let h = harness();
    let api = public(&project(), "api");
    let epochs = h.manager.route_epochs();
    let _deploying = h.manager.begin_deploy(&api);
    let repair = RouteRepair::Create(ProxyRoute::new(
        route_id("api"),
        [Hostname::new("api.example.com").unwrap()],
        RouteTarget::Maintenance,
    ));
    assert!(
        !h.manager
            .repair_route(api.service.id, &epochs, &repair)
            .await
            .unwrap()
    );
    assert_eq!(h.target("api"), None);
}

#[tokio::test]
async fn a_proxy_that_cannot_be_read_fails_the_check() {
    let h = harness();
    h.serve(&[public(&project(), "api")]);
    *h.proxy.fail_list.lock().unwrap() = true;
    assert!(h.keeper.check().await.is_err());
    assert_eq!(h.target("api"), None);
}

#[tokio::test(start_paused = true)]
async fn the_loop_heals_a_wiped_proxy_at_the_next_tick() {
    let h = harness();
    let api = public(&project(), "api");
    h.live(&api, "zefir-shop--api-1").await;
    h.serve(std::slice::from_ref(&api));
    *h.proxy.fail_list.lock().unwrap() = true;

    let shutdown = CancellationToken::new();
    let task = tokio::spawn(Arc::clone(&h.keeper).run(ROUTE_CHECK_INTERVAL, shutdown.clone()));
    tokio::time::sleep(ROUTE_CHECK_INTERVAL / 2).await;
    assert_eq!(h.target("api"), None, "Caddy is down");

    *h.proxy.fail_list.lock().unwrap() = false;
    tokio::time::sleep(ROUTE_CHECK_INTERVAL).await;
    assert_eq!(
        h.target("api"),
        Some(to("zefir-shop--api-1")),
        "set at the next tick"
    );

    h.wipe();
    tokio::time::sleep(ROUTE_CHECK_INTERVAL).await;
    assert_eq!(
        h.target("api"),
        Some(to("zefir-shop--api-1")),
        "healed at the next tick"
    );

    shutdown.cancel();
    task.await.unwrap();
}

#[tokio::test]
async fn services_sharing_a_host_keep_their_own_paths() {
    let h = harness();
    let shop = project();
    let mut web = public(&shop, "web");
    let mut api = public(&shop, "api");
    web.domains[0].hostname = Hostname::new("shop.example").unwrap();
    api.domains[0].hostname = Hostname::new("shop.example").unwrap();
    api.domains[0].path = Some("/api".parse().unwrap());
    h.live(&web, "zefir-shop--web-1").await;
    h.live(&api, "zefir-shop--api-1").await;
    api.service.shed = true;
    h.serve(&[web, api]);

    h.keeper.check().await.unwrap();
    assert_eq!(h.target("web"), Some(to("zefir-shop--web-1")));
    assert_eq!(h.target("api"), Some(RouteTarget::Maintenance));
    let matches = |name: &str| h.proxy.route(route_id(name).as_str()).unwrap().matches;
    assert_eq!(matches("web"), ["shop.example".parse().unwrap()]);
    assert_eq!(matches("api"), ["shop.example/api".parse().unwrap()]);
}
