//! Alert history, alert channels and metric rollups on SQLite.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use zefir_adapters::sqlite::{
    self, Schema, SqliteAlertChannelRepository, SqliteAlertRepository, SqliteMetricRollupRepository,
};
use zefir_domain::monitor::{Aggregate, MetricSubject, Rollup, ServiceRef};
use zefir_domain::ports::{
    AlertChannelRepository, AlertQuery, AlertRepository, MetricRollupRepository, RepositoryError,
};
use zefir_domain::{
    Alert, AlertChannel, AlertChannelId, AlertId, AlertRecord, ChannelKind, DeploymentId, NodeName,
    ProjectName, SealedSecret, ServiceId, ServiceName, Severity, Suppression, Timestamp,
};

fn at(secs: i64) -> Timestamp {
    Timestamp::from_millis(secs * 1_000)
}

fn record(alert: Alert) -> AlertRecord {
    AlertRecord {
        id: AlertId::generate(),
        resolved_at: None,
        notified_at: Some(alert.at),
        suppressed: None,
        alert,
    }
}

#[tokio::test]
async fn alert_history_round_trips_and_resolves_the_open_record() {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let repo = SqliteAlertRepository::new(pool);
    let node = NodeName::new("local").unwrap();
    let service = ServiceRef {
        id: ServiceId::generate(),
        project: ProjectName::new("shop").unwrap(),
        name: ServiceName::new("api").unwrap(),
    };
    let down = record(Alert::service_health(
        &node,
        &service,
        false,
        Some("x"),
        at(1),
    ));
    repo.insert(&down).await.unwrap();
    let mut disk = record(Alert::disk_usage(&node, "/", 90.0, 85.0, true, at(2)));
    disk.notified_at = None;
    disk.suppressed = Some(Suppression::Cooldown);
    repo.insert(&disk).await.unwrap();
    let mut deploy = record(Alert::deploy_failed(
        None,
        &service,
        DeploymentId::generate(),
        "boom",
        false,
        at(3),
    ));
    deploy.resolved_at = Some(at(3));
    repo.insert(&deploy).await.unwrap();

    let all = repo
        .list(AlertQuery {
            limit: 10,
            before: None,
            open_only: false,
        })
        .await
        .unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(all[0], deploy);
    assert_eq!(all[1], disk);
    assert_eq!(all[2], down);

    let open = AlertQuery {
        limit: 10,
        before: None,
        open_only: true,
    };
    assert_eq!(repo.list(open).await.unwrap().len(), 2);
    assert!(
        repo.resolve(&down.alert.fingerprint, at(5), Some(at(5)))
            .await
            .unwrap()
    );
    assert!(
        !repo
            .resolve(&down.alert.fingerprint, at(6), None)
            .await
            .unwrap()
    );
    let open_now = repo.list(open).await.unwrap();
    assert_eq!(open_now, vec![disk.clone()]);

    let page = repo
        .list(AlertQuery {
            limit: 1,
            before: Some(at(3)),
            open_only: false,
        })
        .await
        .unwrap();
    assert_eq!(page[0].id, disk.id);

    assert_eq!(repo.resolve_all_open(at(9)).await.unwrap(), 1);
    assert_eq!(repo.list(open).await.unwrap(), vec![]);
}

fn channel(name: &str) -> AlertChannel {
    AlertChannel {
        id: AlertChannelId::generate(),
        name: name.to_owned(),
        kind: ChannelKind::Slack,
        enabled: true,
        min_severity: Severity::Warning,
        summary: "webhook on hooks.slack.com".to_owned(),
        sealed: SealedSecret {
            key_id: "k1".to_owned(),
            nonce: vec![1; 24],
            ciphertext: vec![2; 40],
        },
        created_at: at(1),
        updated_at: at(1),
    }
}

#[tokio::test]
async fn alert_channels_support_crud_with_unique_names() {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let repo = SqliteAlertChannelRepository::new(pool);
    let mut ops = channel("ops");
    repo.insert(&ops).await.unwrap();
    repo.insert(&channel("alpha")).await.unwrap();
    assert!(matches!(
        repo.insert(&channel("ops")).await,
        Err(RepositoryError::Conflict(_))
    ));
    assert_eq!(repo.get(ops.id).await.unwrap(), Some(ops.clone()));
    let names: Vec<_> = repo
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.name)
        .collect();
    assert_eq!(names, ["alpha", "ops"]);

    ops.enabled = false;
    ops.kind = ChannelKind::Telegram;
    ops.updated_at = at(2);
    repo.update(&ops).await.unwrap();
    assert_eq!(repo.get(ops.id).await.unwrap(), Some(ops.clone()));
    assert!(matches!(
        repo.update(&channel("ghost")).await,
        Err(RepositoryError::NotFound { .. })
    ));
    assert!(repo.delete(ops.id).await.unwrap());
    assert!(!repo.delete(ops.id).await.unwrap());
}

#[tokio::test]
async fn rollups_upsert_query_and_expire() {
    let pool = sqlite::open_in_memory(Schema::Agent).await.unwrap();
    let repo = SqliteMetricRollupRepository::new(pool);
    let svc = MetricSubject::Service(ServiceId::generate());
    let rollup = |subject, bucket: i64, avg: f64| Rollup {
        subject,
        metric: "cpu_percent".to_owned(),
        bucket_start: at(bucket),
        value: Aggregate {
            min: avg - 1.0,
            max: avg + 1.0,
            avg,
            samples: 12,
        },
    };
    repo.upsert(&[
        rollup(MetricSubject::Host, 0, 10.0),
        rollup(MetricSubject::Host, 60, 20.0),
        rollup(svc, 60, 5.0),
    ])
    .await
    .unwrap();
    // Re-writing a bucket replaces it.
    repo.upsert(&[rollup(MetricSubject::Host, 60, 30.0)])
        .await
        .unwrap();
    let host = repo
        .range(MetricSubject::Host, at(0), at(120))
        .await
        .unwrap();
    assert_eq!(host.len(), 2);
    assert!((host[1].value.avg - 30.0).abs() < f64::EPSILON);
    assert_eq!(repo.range(svc, at(0), at(120)).await.unwrap().len(), 1);
    assert_eq!(repo.delete_before(at(60)).await.unwrap(), 1);
    assert_eq!(
        repo.range(MetricSubject::Host, at(0), at(120))
            .await
            .unwrap()
            .len(),
        1
    );
}
