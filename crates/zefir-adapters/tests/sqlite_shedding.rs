//! Priority Shedding state and policy override on SQLite (agent database).
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::time::Duration;

use zefir_adapters::sqlite::{self, Schema, SqliteShedStateRepository};
use zefir_domain::monitor::ServiceRef;
use zefir_domain::ports::ShedStateRepository;
use zefir_domain::shedding::{
    ShedAction, ShedActionKind, ShedEntry, ShedPhase, ShedPolicy, ShedSnapshot,
};
use zefir_domain::{ProjectName, ServiceId, ServiceName, Tier, Timestamp};

fn service(name: &str) -> ServiceRef {
    ServiceRef {
        id: ServiceId::generate(),
        project: ProjectName::new("shop").unwrap(),
        name: ServiceName::new(name).unwrap(),
    }
}

#[tokio::test]
async fn state_round_trips_and_survives_reopening_the_database() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("agent.db");
    let batch = service("batch");
    let api = service("api");
    let state = ShedSnapshot {
        phase: ShedPhase::SheddingT2,
        since: Timestamp::from_millis(5_000),
        last_transition: Some(Timestamp::from_millis(5_000)),
        last_action: Some(ShedAction {
            kind: ShedActionKind::Stop,
            services: vec![api.clone()],
            at: Timestamp::from_millis(5_000),
        }),
        shed: vec![
            ShedEntry {
                service: batch.clone(),
                tier: Tier::Expendable,
                since: Timestamp::from_millis(1_000),
            },
            ShedEntry {
                service: api.clone(),
                tier: Tier::Normal,
                since: Timestamp::from_millis(5_000),
            },
        ],
        restored: vec![service("old")],
        pinned: vec![ServiceId::generate()],
        paused: true,
    };
    {
        let pool = sqlite::open(&path, Schema::Agent, 1).await.unwrap();
        let repo = SqliteShedStateRepository::new(pool.clone());
        assert_eq!(repo.load_state().await.unwrap(), None);
        repo.save_state(&ShedSnapshot::initial(Timestamp::EPOCH))
            .await
            .unwrap();
        repo.save_state(&state).await.unwrap();
        pool.close().await;
    }
    let pool = sqlite::open(&path, Schema::Agent, 1).await.unwrap();
    let repo = SqliteShedStateRepository::new(pool);
    assert_eq!(repo.load_state().await.unwrap(), Some(state));
}

#[tokio::test]
async fn policy_override_is_independent_of_the_state() {
    let pool = sqlite::open_in_memory(Schema::Agent).await.unwrap();
    let repo = SqliteShedStateRepository::new(pool);
    assert_eq!(repo.load_policy().await.unwrap(), None);

    let mut policy = ShedPolicy {
        enabled: false,
        cooldown: Duration::from_millis(1_500),
        ..ShedPolicy::default()
    };
    policy.expendable.memory_percent = 80.5;
    repo.save_policy(Some(policy)).await.unwrap();
    assert_eq!(repo.load_policy().await.unwrap(), Some(policy));

    // Saving the state keeps the override, and vice versa.
    let state = ShedSnapshot::initial(Timestamp::from_millis(9));
    repo.save_state(&state).await.unwrap();
    assert_eq!(repo.load_policy().await.unwrap(), Some(policy));
    repo.save_policy(None).await.unwrap();
    assert_eq!(repo.load_policy().await.unwrap(), None);
    assert_eq!(repo.load_state().await.unwrap(), Some(state));
}
