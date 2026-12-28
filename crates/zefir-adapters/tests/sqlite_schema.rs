//! Migrations apply cleanly and connections are configured as documented.
#![cfg(feature = "sqlite")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use sqlx::Row;
use zefir_adapters::sqlite::{self, Schema};

async fn tables(pool: &sqlx::SqlitePool) -> Vec<String> {
    sqlx::query(
        "SELECT name FROM sqlite_schema WHERE type = 'table' \
         AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '_sqlx_%' ORDER BY name",
    )
    .fetch_all(pool)
    .await
    .unwrap()
    .iter()
    .map(|row| row.get::<String, _>("name"))
    .collect()
}

#[tokio::test]
async fn control_schema_has_every_planned_table() {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let mut expected = vec![
        "users",
        "api_tokens",
        "nodes",
        "node_tags",
        "projects",
        "services",
        "service_domains",
        "service_probes",
        "secrets",
        "releases",
        "deployments",
        "deployment_events",
        "shed_rules",
        "alert_channels",
        "alerts",
        "metric_rollups",
        "audit_log",
        "sessions",
        "webhook_nonces",
        "enroll_tokens",
        "service_webhooks",
        "pki",
        "registry_credentials",
        "update_settings",
        "update_state",
        "github_apps",
        "github_installations",
        "github_states",
        "github_deliveries",
        "service_git_sources",
        "builds",
        "build_logs",
        "backup_destinations",
        "backup_policies",
        "backups",
    ];
    expected.sort_unstable();
    assert_eq!(tables(&pool).await, expected);
}

#[tokio::test]
async fn agent_schema_has_every_planned_table() {
    let pool = sqlite::open_in_memory(Schema::Agent).await.unwrap();
    let mut expected = vec![
        "desired_services",
        "secrets_cache",
        "shed_state",
        "applied_commands",
        "outbox_events",
        "metric_rollups",
        "service_instances",
        "releases",
        "deployments",
        "deployment_events",
        "identity",
        "backup_jobs",
    ];
    expected.sort_unstable();
    assert_eq!(tables(&pool).await, expected);
}

#[tokio::test]
async fn file_database_uses_wal_and_foreign_keys() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cp.db");
    let pool = sqlite::open(&path, Schema::Control, 4).await.unwrap();

    let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(mode, "wal");
    let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(fk, 1);
    pool.close().await;

    // Reopening an already migrated database is a no-op.
    let pool = sqlite::open(&path, Schema::Control, 1).await.unwrap();
    assert!(tables(&pool).await.contains(&"projects".to_owned()));
}

#[tokio::test]
async fn foreign_keys_and_checks_are_enforced() {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let orphan = sqlx::query(
        "INSERT INTO services (id, project_id, name, image, tier, stop_grace_ms, desired_state, \
         created_at, updated_at) VALUES ('s', 'missing', 'api', 'nginx', 'normal', 0, 'running', 0, 0)",
    )
    .execute(&pool)
    .await;
    assert!(orphan.is_err(), "unknown project must be rejected");

    let bad_tier = sqlx::query(
        "INSERT INTO projects (id, name, created_at) VALUES ('p', 'shop', 0); \
         INSERT INTO services (id, project_id, name, image, tier, stop_grace_ms, desired_state, \
         created_at, updated_at) VALUES ('s', 'p', 'api', 'nginx', 'gold', 0, 'running', 0, 0)",
    )
    .execute(&pool)
    .await;
    assert!(bad_tier.is_err(), "unknown tier must be rejected");
}

#[tokio::test]
async fn only_one_active_deployment_per_service() {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    sqlx::query(
        "INSERT INTO projects (id, name, created_at) VALUES ('p', 'shop', 0); \
         INSERT INTO services (id, project_id, name, image, tier, stop_grace_ms, desired_state, \
         created_at, updated_at) VALUES ('s', 'p', 'api', 'nginx', 'normal', 0, 'running', 0, 0); \
         INSERT INTO releases (id, service_id, image, created_at) VALUES ('r', 's', 'nginx', 0); \
         INSERT INTO deployments (id, service_id, release_id, status, started_at) \
         VALUES ('d1', 's', 'r', 'succeeded', 0), ('d2', 's', 'r', 'probing', 1);",
    )
    .execute(&pool)
    .await
    .unwrap();
    let second_active = sqlx::query(
        "INSERT INTO deployments (id, service_id, release_id, status, started_at) \
         VALUES ('d3', 's', 'r', 'queued', 2)",
    )
    .execute(&pool)
    .await;
    assert!(
        second_active.is_err(),
        "the deploy lock must reject a second active deployment"
    );
}

#[tokio::test]
async fn rebuilding_the_alerts_table_keeps_the_history() {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    let mut files: Vec<_> = std::fs::read_dir("migrations/control")
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    let rebuild = files
        .iter()
        .position(|f| f.ends_with("0022_backup_alerts.sql"))
        .unwrap();
    let apply = async |path: &std::path::Path| {
        let sql = std::fs::read_to_string(path).unwrap();
        sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
            .execute(&pool)
            .await
            .unwrap();
    };
    for file in &files[..rebuild] {
        apply(file).await;
    }
    let insert = |id: &str, kind: &str| {
        sqlx::query(
            "INSERT INTO alerts (id, kind, severity, fingerprint, title, created_at, suppressed) \
             VALUES (?, ?, 'warning', 'f', 't', 7, 'cooldown')",
        )
        .bind(id.to_owned())
        .bind(kind.to_owned())
        .execute(&pool)
    };
    insert("a", "deploy_failed").await.unwrap();
    insert("b", "backup_failed").await.unwrap_err();
    apply(&files[rebuild]).await;
    insert("b", "backup_failed").await.unwrap();
    let kept: (String, i64, String) =
        sqlx::query_as("SELECT kind, created_at, suppressed FROM alerts WHERE id = 'a'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(kept, ("deploy_failed".into(), 7, "cooldown".into()));
}
