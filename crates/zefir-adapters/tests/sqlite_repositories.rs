//! Round-trip and constraint tests for the SQLite repositories.
#![cfg(feature = "sqlite")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::num::{NonZeroU16, NonZeroU32};
use std::time::Duration;

use zefir_adapters::sqlite::{
    self, Schema, SqliteDomainRepository, SqliteProjectRepository, SqliteServiceRepository,
};
use zefir_domain::ports::{
    DomainRepository, ProjectRepository, RepositoryError, ServiceRepository,
};
use zefir_domain::{
    DeployStrategy, DesiredState, DisplayName, DomainId, EnvKey, Exposure, Hostname, ImageRef,
    ProbeKind, ProbeSpec, Project, ProjectId, ProjectName, SecretRef, Service, ServiceDomain,
    ServiceId, ServiceName, Tier, Timestamp,
};

struct Repos {
    projects: SqliteProjectRepository,
    services: SqliteServiceRepository,
    domains: SqliteDomainRepository,
}

async fn repos() -> Repos {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    Repos {
        projects: SqliteProjectRepository::new(pool.clone()),
        services: SqliteServiceRepository::new(pool.clone()),
        domains: SqliteDomainRepository::new(pool),
    }
}

fn project(name: &str) -> Project {
    Project::new(
        ProjectId::generate(),
        ProjectName::new(name).unwrap(),
        Timestamp::from_millis(1_000),
    )
}

fn service(project: &Project, name: &str) -> Service {
    Service::new(
        ServiceId::generate(),
        project.id,
        ServiceName::new(name).unwrap(),
        ImageRef::new("traefik/whoami:v1.10").unwrap(),
        Timestamp::from_millis(2_000),
    )
}

fn full_service(project: &Project) -> Service {
    let mut svc = service(project, "api");
    svc.tier = Tier::Critical;
    svc.exposure = Exposure::Public {
        port: NonZeroU16::new(8080).unwrap(),
    };
    svc.env.insert(EnvKey::new("RUST_LOG").unwrap(), "info");
    svc.env.insert(EnvKey::new("EMPTY").unwrap(), "");
    svc.secrets = vec![SecretRef {
        key: EnvKey::new("DATABASE_URL").unwrap(),
    }];
    svc.probe = Some(ProbeSpec {
        port: NonZeroU16::new(8081),
        healthy_threshold: NonZeroU32::new(2).unwrap(),
        ..ProbeSpec::http("/healthz").unwrap()
    });
    svc.migrate_cmd = Some(vec!["./migrate".into(), "up".into()]);
    svc.command = Some(vec!["serve".into(), "--verbose".into()]);
    svc.connection = Some(zefir_domain::ServiceConnection {
        scheme: "postgresql".into(),
        username: Some("app".into()),
        port: NonZeroU16::new(5432).unwrap(),
        database: Some("app".into()),
        params: Some("sslmode=disable".into()),
        password_secret: Some(EnvKey::new("POSTGRES_PASSWORD").unwrap()),
        url_secret: Some(EnvKey::new("DB_URL").unwrap()),
    });
    svc.volumes = vec![
        zefir_domain::Volume {
            source: "pgdata".parse().unwrap(),
            target: "/var/lib/data".parse().unwrap(),
            read_only: false,
        },
        zefir_domain::Volume {
            source: "/srv/acme/uploads".parse().unwrap(),
            target: "/app/uploads".parse().unwrap(),
            read_only: true,
        },
    ];
    svc.stop_grace = Duration::from_millis(12_500);
    svc.desired_state = DesiredState::Stopped;
    svc.shed = true;
    svc.placement = Some("tags:arm64,prod".parse().unwrap());
    svc
}

fn domain(service: &Service, hostname: &str) -> ServiceDomain {
    ServiceDomain {
        id: DomainId::generate(),
        service_id: service.id,
        hostname: Hostname::new(hostname).unwrap(),
        path: None,
        created_at: Timestamp::from_millis(3_000),
    }
}

#[tokio::test]
async fn projects_round_trip() {
    let r = repos().await;
    let mut shop = project("shop");
    shop.internal_network = true;
    r.projects.insert(&shop).await.unwrap();
    r.projects.insert(&project("blog")).await.unwrap();

    assert_eq!(r.projects.get(shop.id).await.unwrap(), Some(shop.clone()));
    assert_eq!(
        r.projects.find_by_name(&shop.name).await.unwrap(),
        Some(shop.clone())
    );
    let names: Vec<_> = r
        .projects
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.name)
        .collect();
    assert_eq!(
        names,
        ["blog", "shop"].map(|n| ProjectName::new(n).unwrap())
    );

    shop.internal_network = false;
    r.projects.update(&shop).await.unwrap();
    assert!(
        !r.projects
            .get(shop.id)
            .await
            .unwrap()
            .unwrap()
            .internal_network
    );

    r.projects.delete(shop.id).await.unwrap();
    assert_eq!(r.projects.get(shop.id).await.unwrap(), None);
}

#[tokio::test]
async fn project_display_names_round_trip_and_clear() {
    let r = repos().await;
    let mut shop = project("shop");
    shop.display_name = Some(DisplayName::new("Tienda en línea").unwrap());
    r.projects.insert(&shop).await.unwrap();
    assert_eq!(r.projects.get(shop.id).await.unwrap(), Some(shop.clone()));

    shop.display_name = Some(DisplayName::new("Online Shop").unwrap());
    r.projects.update(&shop).await.unwrap();
    let stored = r.projects.find_by_name(&shop.name).await.unwrap().unwrap();
    assert_eq!(stored.display_name.unwrap().as_str(), "Online Shop");

    shop.display_name = None;
    r.projects.update(&shop).await.unwrap();
    assert_eq!(
        r.projects.get(shop.id).await.unwrap().unwrap().display_name,
        None
    );
}

#[tokio::test]
async fn duplicate_project_names_conflict() {
    let r = repos().await;
    r.projects.insert(&project("shop")).await.unwrap();
    let err = r.projects.insert(&project("shop")).await.unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err:?}");
}

#[tokio::test]
async fn updating_a_missing_record_is_not_found() {
    let r = repos().await;
    let shop = project("shop");
    let err = r.projects.update(&shop).await.unwrap_err();
    assert!(matches!(
        err,
        RepositoryError::NotFound {
            entity: "project",
            ..
        }
    ));
    let err = r.services.update(&service(&shop, "api")).await.unwrap_err();
    assert!(matches!(
        err,
        RepositoryError::NotFound {
            entity: "service",
            ..
        }
    ));
}

#[tokio::test]
async fn services_round_trip_with_every_field() {
    let r = repos().await;
    let shop = project("shop");
    r.projects.insert(&shop).await.unwrap();

    let api = full_service(&shop);
    let db = service(&shop, "db");
    r.services.insert(&api).await.unwrap();
    r.services.insert(&db).await.unwrap();

    assert_eq!(r.services.get(api.id).await.unwrap(), Some(api.clone()));
    assert_eq!(r.services.get(db.id).await.unwrap(), Some(db.clone()));
    assert_eq!(
        r.services.find_by_name(shop.id, &api.name).await.unwrap(),
        Some(api.clone())
    );
    let listed = r.services.list_by_project(shop.id).await.unwrap();
    assert_eq!(listed, vec![api, db]);
}

#[tokio::test]
async fn service_updates_replace_the_probe() {
    let r = repos().await;
    let shop = project("shop");
    r.projects.insert(&shop).await.unwrap();
    let mut api = full_service(&shop);
    r.services.insert(&api).await.unwrap();

    api.image = ImageRef::new("traefik/whoami:v1.11").unwrap();
    api.probe = Some(ProbeSpec {
        kind: ProbeKind::Tcp,
        ..ProbeSpec::tcp()
    });
    api.updated_at = Timestamp::from_millis(9_000);
    r.services.update(&api).await.unwrap();
    assert_eq!(r.services.get(api.id).await.unwrap(), Some(api.clone()));

    api.probe = None;
    r.services.update(&api).await.unwrap();
    assert_eq!(r.services.get(api.id).await.unwrap().unwrap().probe, None);

    // Placements are written and cleared.
    api.placement = Some("node:edge-1".parse().unwrap());
    r.services.update(&api).await.unwrap();
    assert_eq!(r.services.get(api.id).await.unwrap(), Some(api.clone()));
    api.placement = None;
    r.services.update(&api).await.unwrap();
    assert_eq!(
        r.services.get(api.id).await.unwrap().unwrap().placement,
        None
    );
}

#[tokio::test]
async fn a_malformed_stored_placement_is_corrupt() {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let projects = SqliteProjectRepository::new(pool.clone());
    let services = SqliteServiceRepository::new(pool.clone());
    let shop = project("shop");
    projects.insert(&shop).await.unwrap();
    let api = service(&shop, "api");
    services.insert(&api).await.unwrap();
    sqlx::query("UPDATE services SET placement = 'somewhere'")
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        services.get(api.id).await.unwrap_err(),
        RepositoryError::Corrupt(_)
    ));
}

#[tokio::test]
async fn service_updates_replace_the_volumes() {
    let r = repos().await;
    let shop = project("shop");
    r.projects.insert(&shop).await.unwrap();
    let mut api = full_service(&shop);
    r.services.insert(&api).await.unwrap();

    api.volumes.truncate(1);
    api.volumes[0].read_only = true;
    r.services.update(&api).await.unwrap();
    assert_eq!(r.services.get(api.id).await.unwrap(), Some(api.clone()));

    api.volumes.clear();
    r.services.update(&api).await.unwrap();
    assert_eq!(r.services.get(api.id).await.unwrap(), Some(api));
}

#[tokio::test]
async fn deploy_strategies_are_stored_and_default_to_blue_green() {
    let r = repos().await;
    let shop = project("shop");
    r.projects.insert(&shop).await.unwrap();
    let mut api = full_service(&shop);
    r.services.insert(&api).await.unwrap();
    assert_eq!(
        r.services
            .get(api.id)
            .await
            .unwrap()
            .unwrap()
            .deploy_strategy,
        DeployStrategy::BlueGreen
    );
    api.deploy_strategy = DeployStrategy::StopFirst;
    r.services.update(&api).await.unwrap();
    assert_eq!(r.services.get(api.id).await.unwrap(), Some(api));
}

#[tokio::test]
async fn existing_services_have_no_volumes_and_malformed_ones_are_corrupt() {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    // A row written without the column (as before migration 0011) has none.
    sqlx::query(
        "INSERT INTO projects (id, name, created_at) \
         VALUES ('0190a3a1-0000-7000-8000-000000000001', 'shop', 0); \
         INSERT INTO services (id, project_id, name, image, tier, stop_grace_ms, \
         desired_state, created_at, updated_at) \
         VALUES ('0190a3a1-0000-7000-8000-000000000002', '0190a3a1-0000-7000-8000-000000000001', \
         'api', 'acme/api:1', 'normal', 0, 'running', 0, 0);",
    )
    .execute(&pool)
    .await
    .unwrap();
    let services = SqliteServiceRepository::new(pool.clone());
    let id: ServiceId = "0190a3a1-0000-7000-8000-000000000002".parse().unwrap();
    let existing = services.get(id).await.unwrap().unwrap();
    assert_eq!(existing.volumes, Vec::new());
    assert_eq!(existing.deploy_strategy, DeployStrategy::BlueGreen);

    for bad in [
        "not json",
        r#"[{"source": "./data", "target": "/data"}]"#,
        r#"[{"source": "data", "target": "data"}]"#,
    ] {
        sqlx::query("UPDATE services SET volumes = ?")
            .bind(bad)
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            matches!(
                services.get(id).await.unwrap_err(),
                RepositoryError::Corrupt(_)
            ),
            "{bad}"
        );
    }
}

#[tokio::test]
async fn service_names_are_unique_per_project_only() {
    let r = repos().await;
    let (shop, blog) = (project("shop"), project("blog"));
    r.projects.insert(&shop).await.unwrap();
    r.projects.insert(&blog).await.unwrap();

    r.services.insert(&service(&shop, "api")).await.unwrap();
    r.services.insert(&service(&blog, "api")).await.unwrap();
    let err = r.services.insert(&service(&shop, "api")).await.unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err:?}");
}

#[tokio::test]
async fn services_require_an_existing_project() {
    let r = repos().await;
    let err = r
        .services
        .insert(&service(&project("ghost"), "api"))
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err:?}");
}

#[tokio::test]
async fn domains_round_trip_and_are_globally_unique() {
    let r = repos().await;
    let shop = project("shop");
    r.projects.insert(&shop).await.unwrap();
    let api = full_service(&shop);
    let web = service(&shop, "web");
    r.services.insert(&api).await.unwrap();
    r.services.insert(&web).await.unwrap();

    let www = domain(&api, "www.shop.example");
    let apex = domain(&api, "shop.example");
    r.domains.insert(&www).await.unwrap();
    r.domains.insert(&apex).await.unwrap();

    assert_eq!(
        r.domains.list_by_service(api.id).await.unwrap(),
        vec![apex.clone(), www.clone()]
    );
    assert_eq!(
        r.domains.list_by_hostname(&www.hostname).await.unwrap(),
        vec![www.clone()]
    );

    let err = r
        .domains
        .insert(&domain(&web, "shop.example"))
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err:?}");

    r.domains.delete(www.id).await.unwrap();
    assert_eq!(r.domains.list_by_service(api.id).await.unwrap(), vec![apex]);
}

#[tokio::test]
async fn a_hostname_is_shared_by_path() {
    let r = repos().await;
    let shop = project("shop");
    r.projects.insert(&shop).await.unwrap();
    let api = full_service(&shop);
    let web = service(&shop, "web");
    r.services.insert(&api).await.unwrap();
    r.services.insert(&web).await.unwrap();
    let at = |service: &Service, path: &str| ServiceDomain {
        path: Some(path.parse().unwrap()),
        ..domain(service, "shop.example")
    };

    let root = domain(&web, "shop.example");
    let v1 = at(&api, "/api");
    let v2 = at(&web, "/api/v2");
    for d in [&v2, &root, &v1] {
        r.domains.insert(d).await.unwrap();
    }
    assert_eq!(
        r.domains.list_by_hostname(&root.hostname).await.unwrap(),
        vec![root.clone(), v1.clone(), v2.clone()]
    );
    assert_eq!(
        r.domains.list_by_service(web.id).await.unwrap(),
        vec![root, v2]
    );
    for taken in [at(&web, "/api"), domain(&api, "shop.example")] {
        let err = r.domains.insert(&taken).await.unwrap_err();
        assert!(matches!(err, RepositoryError::Conflict(_)), "{err:?}");
    }
}

#[tokio::test]
async fn deleting_a_project_cascades_to_services_and_domains() {
    let r = repos().await;
    let shop = project("shop");
    r.projects.insert(&shop).await.unwrap();
    let api = full_service(&shop);
    r.services.insert(&api).await.unwrap();
    let d = domain(&api, "shop.example");
    r.domains.insert(&d).await.unwrap();

    r.projects.delete(shop.id).await.unwrap();
    assert_eq!(r.services.get(api.id).await.unwrap(), None);
    assert_eq!(
        r.domains.list_by_hostname(&d.hostname).await.unwrap(),
        vec![]
    );
}
