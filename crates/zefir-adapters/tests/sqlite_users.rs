//! Tests for the user, session and audit repositories and the M5 migration.
#![cfg(feature = "sqlite")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::str::FromStr;

use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository, SqlitePool,
    SqliteSessionRepository, SqliteUserRepository,
};
use zefir_domain::ports::{
    ApiTokenRepository, AuditRepository, RepositoryError, SessionRepository, UserRepository,
};
use zefir_domain::{
    Actor, ActorKind, ApiToken, ApiTokenId, AuditEntry, Scope, Session, SessionId, Timestamp, User,
    UserId, Username,
};

fn user(name: &str) -> User {
    User {
        id: UserId::generate(),
        username: Username::new(name).unwrap(),
        password_hash: format!("$argon2id$hash-of-{name}"),
        role: Scope::Admin,
        created_at: Timestamp::from_millis(1),
        updated_at: Timestamp::from_millis(1),
    }
}

fn session(user: UserId, hash: u8, created: i64) -> Session {
    Session {
        id: SessionId::generate(),
        token_hash: vec![hash; 32],
        user_id: user,
        csrf_token: format!("csrf-{hash}"),
        created_at: Timestamp::from_millis(created),
        expires_at: Timestamp::from_millis(created + 1_000),
        last_seen_at: Timestamp::from_millis(created),
        ip: Some("203.0.113.7".into()),
        user_agent: None,
    }
}

async fn control() -> SqlitePool {
    sqlite::open_in_memory(Schema::Control).await.unwrap()
}

#[tokio::test]
async fn users_crud_and_username_conflicts() {
    let repo = SqliteUserRepository::new(control().await);
    assert_eq!(repo.count().await.unwrap(), 0);

    let bob = user("bob");
    let alice = user("alice");
    repo.insert(&bob).await.unwrap();
    repo.insert(&alice).await.unwrap();
    assert_eq!(repo.count().await.unwrap(), 2);

    let taken = User {
        id: UserId::generate(),
        ..bob.clone()
    };
    assert!(matches!(
        repo.insert(&taken).await,
        Err(RepositoryError::Conflict(_))
    ));

    assert_eq!(repo.get(bob.id).await.unwrap(), Some(bob.clone()));
    assert_eq!(repo.get(UserId::generate()).await.unwrap(), None);
    assert_eq!(
        repo.find_by_username(&Username::new("alice").unwrap())
            .await
            .unwrap(),
        Some(alice.clone())
    );
    assert_eq!(
        repo.find_by_username(&Username::new("Alice").unwrap())
            .await
            .unwrap(),
        None,
        "usernames are case-sensitive"
    );
    assert_eq!(repo.list().await.unwrap(), [alice.clone(), bob.clone()]);

    repo.set_password(bob.id, "$argon2id$new", Timestamp::from_millis(9))
        .await
        .unwrap();
    repo.set_role(bob.id, Scope::Deploy, Timestamp::from_millis(9))
        .await
        .unwrap();
    assert!(matches!(
        repo.set_role(UserId::generate(), Scope::Read, Timestamp::EPOCH)
            .await,
        Err(RepositoryError::NotFound { entity: "user", .. })
    ));
    let updated = repo.get(bob.id).await.unwrap().unwrap();
    assert_eq!(updated.role, Scope::Deploy);
    assert_eq!(updated.password_hash, "$argon2id$new");
    assert_eq!(updated.updated_at, Timestamp::from_millis(9));
    assert_eq!(updated.created_at, bob.created_at);
    assert!(matches!(
        repo.set_password(UserId::generate(), "x", Timestamp::EPOCH)
            .await,
        Err(RepositoryError::NotFound { entity: "user", .. })
    ));

    assert!(repo.delete(bob.id).await.unwrap());
    assert!(!repo.delete(bob.id).await.unwrap());
    assert_eq!(repo.count().await.unwrap(), 1);
}

#[tokio::test]
async fn deleting_a_user_revokes_its_sessions_and_tokens() {
    let pool = control().await;
    let users = SqliteUserRepository::new(pool.clone());
    let sessions = SqliteSessionRepository::new(pool.clone());
    let tokens = SqliteApiTokenRepository::new(pool);
    let bob = user("bob");
    users.insert(&bob).await.unwrap();
    sessions.insert(&session(bob.id, 1, 10)).await.unwrap();
    tokens
        .insert(&ApiToken {
            id: ApiTokenId::generate(),
            name: "ci".into(),
            token_hash: vec![9; 32],
            scopes: BTreeSet::from([Scope::Read]),
            user_id: Some(bob.id),
            created_at: Timestamp::EPOCH,
            expires_at: None,
            last_used_at: None,
        })
        .await
        .unwrap();

    assert!(users.delete(bob.id).await.unwrap());
    assert_eq!(sessions.list_by_user(bob.id).await.unwrap(), []);
    assert_eq!(tokens.list().await.unwrap(), []);
}

#[tokio::test]
async fn sessions_are_found_touched_listed_and_revoked() {
    let pool = control().await;
    let users = SqliteUserRepository::new(pool.clone());
    let repo = SqliteSessionRepository::new(pool);
    let bob = user("bob");
    let alice = user("alice");
    users.insert(&bob).await.unwrap();
    users.insert(&alice).await.unwrap();

    let first = session(bob.id, 1, 10);
    let second = Session {
        user_agent: Some("curl/8".into()),
        ip: None,
        ..session(bob.id, 2, 20)
    };
    let other = session(alice.id, 3, 30);
    for s in [&first, &second, &other] {
        repo.insert(s).await.unwrap();
    }

    let duplicate_hash = Session {
        id: SessionId::generate(),
        ..first.clone()
    };
    assert!(matches!(
        repo.insert(&duplicate_hash).await,
        Err(RepositoryError::Conflict(_))
    ));
    let unknown_user = session(UserId::generate(), 4, 40);
    assert!(matches!(
        repo.insert(&unknown_user).await,
        Err(RepositoryError::Conflict(_))
    ));

    assert_eq!(
        repo.find_by_hash(&[2; 32]).await.unwrap(),
        Some(second.clone())
    );
    assert_eq!(repo.find_by_hash(&[7; 32]).await.unwrap(), None);

    repo.touch(first.id, Timestamp::from_millis(50))
        .await
        .unwrap();
    repo.touch(SessionId::generate(), Timestamp::from_millis(50))
        .await
        .unwrap();
    let listed = repo.list_by_user(bob.id).await.unwrap();
    assert_eq!(
        listed.iter().map(|s| s.id).collect::<Vec<_>>(),
        [second.id, first.id],
        "most recent first"
    );
    assert_eq!(listed[1].last_seen_at, Timestamp::from_millis(50));

    assert!(repo.delete(second.id).await.unwrap());
    assert!(!repo.delete(second.id).await.unwrap());
    assert_eq!(repo.list_by_user(alice.id).await.unwrap(), [other]);
}

#[tokio::test]
async fn delete_by_user_keeps_the_current_session_and_spares_other_users() {
    let pool = control().await;
    let users = SqliteUserRepository::new(pool.clone());
    let repo = SqliteSessionRepository::new(pool);
    let bob = user("bob");
    let alice = user("alice");
    users.insert(&bob).await.unwrap();
    users.insert(&alice).await.unwrap();
    let current = session(bob.id, 1, 10);
    for s in [
        &current,
        &session(bob.id, 2, 20),
        &session(bob.id, 3, 30),
        &session(alice.id, 4, 40),
    ] {
        repo.insert(s).await.unwrap();
    }

    assert_eq!(
        repo.delete_by_user(bob.id, Some(current.id)).await.unwrap(),
        2
    );
    assert_eq!(repo.list_by_user(bob.id).await.unwrap(), [current]);
    assert_eq!(repo.delete_by_user(bob.id, None).await.unwrap(), 1);
    assert_eq!(repo.list_by_user(bob.id).await.unwrap(), []);
    assert_eq!(repo.list_by_user(alice.id).await.unwrap().len(), 1);
}

#[tokio::test]
async fn purge_removes_expired_and_idle_sessions() {
    let pool = control().await;
    let users = SqliteUserRepository::new(pool.clone());
    let repo = SqliteSessionRepository::new(pool);
    let bob = user("bob");
    users.insert(&bob).await.unwrap();

    let at = |created, expires, seen, hash| Session {
        created_at: Timestamp::from_millis(created),
        expires_at: Timestamp::from_millis(expires),
        last_seen_at: Timestamp::from_millis(seen),
        ..session(bob.id, hash, created)
    };
    let expired = at(0, 100, 95, 1);
    let idle = at(0, 1_000, 40, 2);
    let active = at(0, 1_000, 90, 3);
    let expires_now = at(0, 100, 99, 4);
    for s in [&expired, &idle, &active, &expires_now] {
        repo.insert(s).await.unwrap();
    }

    // now = 100, idle timeout 50 ms -> idle_before = 50.
    let purged = repo
        .purge(Timestamp::from_millis(100), Timestamp::from_millis(50))
        .await
        .unwrap();
    assert_eq!(purged, 3);
    assert_eq!(repo.list_by_user(bob.id).await.unwrap(), [active]);
}

fn entry(action: &str, at: i64) -> AuditEntry {
    AuditEntry {
        id: 0,
        at: Timestamp::from_millis(at),
        actor: Actor {
            kind: ActorKind::User,
            id: Some("u1".into()),
            name: Some("bob".into()),
        },
        action: action.into(),
        target: format!("/api/v1/{action}"),
        ip: Some("198.51.100.1".into()),
        status: Some(204),
        details: r#"{"k":"v"}"#.into(),
    }
}

#[tokio::test]
async fn audit_entries_round_trip_with_every_actor_kind() {
    let repo = SqliteAuditRepository::new(control().await);
    for (i, kind) in [
        ActorKind::User,
        ActorKind::Token,
        ActorKind::Webhook,
        ActorKind::System,
        ActorKind::Anonymous,
    ]
    .into_iter()
    .enumerate()
    {
        let mut e = entry("auth.login", 1);
        e.actor.kind = kind;
        let id = repo.record(&e).await.unwrap();
        assert_eq!(id, i64::try_from(i).unwrap() + 1);
    }
    let bare = AuditEntry {
        actor: Actor::system(),
        ip: None,
        status: None,
        ..entry("server.start", 2)
    };
    let id = repo.record(&bare).await.unwrap();

    let listed = repo.list(10, None).await.unwrap();
    assert_eq!(listed.len(), 6);
    assert_eq!(listed[0], AuditEntry { id, ..bare });
    assert_eq!(listed[1].actor.kind, ActorKind::Anonymous);
    assert_eq!(
        listed[5],
        AuditEntry {
            id: 1,
            ..entry("auth.login", 1)
        }
    );
}

#[tokio::test]
async fn audit_pages_newest_first_with_a_before_cursor() {
    let repo = SqliteAuditRepository::new(control().await);
    for i in 1..=5 {
        repo.record(&entry(&format!("a{i}"), i)).await.unwrap();
    }
    let ids = |page: Vec<AuditEntry>| page.into_iter().map(|e| e.id).collect::<Vec<_>>();

    assert_eq!(ids(repo.list(2, None).await.unwrap()), [5, 4]);
    assert_eq!(ids(repo.list(2, Some(4)).await.unwrap()), [3, 2]);
    assert_eq!(ids(repo.list(2, Some(2)).await.unwrap()), [1]);
    assert_eq!(ids(repo.list(2, Some(1)).await.unwrap()), Vec::<i64>::new());
    assert_eq!(ids(repo.list(0, None).await.unwrap()), Vec::<i64>::new());
    assert_eq!(
        ids(repo.list(usize::MAX, None).await.unwrap()),
        [5, 4, 3, 2, 1]
    );
}

/// Applies the control migrations up to `version` on a fresh in-memory database.
async fn control_at(version: i64) -> SqlitePool {
    let options = SqliteConnectOptions::from_str("sqlite::memory:")
        .unwrap()
        .foreign_keys(true);
    let pool = SqlitePoolOptions::new()
        .min_connections(1)
        .max_connections(1)
        .idle_timeout(None)
        .max_lifetime(None)
        .connect_with(options)
        .await
        .unwrap();
    sqlx::migrate!("./migrations/control")
        .run_to(version, &pool)
        .await
        .unwrap();
    pool
}

#[tokio::test]
async fn migration_grants_admin_to_unscoped_tokens_and_keeps_audit_rows() {
    let pool = control_at(5).await;
    sqlx::query(
        "INSERT INTO api_tokens (id, name, token_hash, scopes, created_at) VALUES \
         (?, 'legacy', x'01', '[]', 0), \
         (?, 'blank', x'02', '', 0), \
         (?, 'scoped', x'03', '[\"read\"]', 0); \
         INSERT INTO audit_log (id, actor_kind, actor_id, action, target, details, at) \
         VALUES (7, 'token', 't1', 'service.deploy', '/x', '{}', 42);",
    )
    .bind(ApiTokenId::generate().to_string())
    .bind(ApiTokenId::generate().to_string())
    .bind(ApiTokenId::generate().to_string())
    .execute(&pool)
    .await
    .unwrap();

    sqlx::migrate!("./migrations/control")
        .run(&pool)
        .await
        .unwrap();

    let tokens = SqliteApiTokenRepository::new(pool.clone())
        .list()
        .await
        .unwrap();
    let scopes = |name: &str| {
        tokens
            .iter()
            .find(|t| t.name == name)
            .map(|t| t.scopes.clone())
            .unwrap()
    };
    assert_eq!(scopes("legacy"), BTreeSet::from([Scope::Admin]));
    assert_eq!(scopes("blank"), BTreeSet::from([Scope::Admin]));
    assert_eq!(scopes("scoped"), BTreeSet::from([Scope::Read]));

    let audit = SqliteAuditRepository::new(pool);
    assert_eq!(
        audit.list(10, None).await.unwrap(),
        [AuditEntry {
            id: 7,
            at: Timestamp::from_millis(42),
            actor: Actor {
                kind: ActorKind::Token,
                id: Some("t1".into()),
                name: None,
            },
            action: "service.deploy".into(),
            target: "/x".into(),
            ip: None,
            status: None,
            details: "{}".into(),
        }]
    );
    let next = audit.record(&entry("later", 50)).await.unwrap();
    assert!(next > 7, "ids keep increasing after the rebuild");
}

#[tokio::test]
async fn users_created_before_roles_stay_administrators() {
    let pool = control_at(19).await;
    let id = UserId::generate();
    sqlx::query(
        "INSERT INTO users (id, username, password_hash, created_at, updated_at) \
         VALUES (?, 'old', 'x', 1, 1)",
    )
    .bind(id.to_string())
    .execute(&pool)
    .await
    .unwrap();
    sqlx::migrate!("./migrations/control")
        .run(&pool)
        .await
        .unwrap();
    let user = SqliteUserRepository::new(pool.clone())
        .get(id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(user.role, Scope::Admin);
    let unknown = sqlx::query("UPDATE users SET role = 'root'")
        .execute(&pool)
        .await;
    assert!(unknown.is_err());
}

#[tokio::test]
async fn audit_status_must_be_an_http_status() {
    let pool = control().await;
    let bad = sqlx::query(
        "INSERT INTO audit_log (actor_kind, action, status, at) VALUES ('system', 'x', 42, 0)",
    )
    .execute(&pool)
    .await;
    assert!(bad.is_err());
}
