//! Tests for the node repository (`cp.db`: `nodes`, `node_tags`).
#![cfg(feature = "sqlite")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use zefir_adapters::sqlite::{self, Schema, SqliteNodeRepository, SqlitePool};
use zefir_domain::ports::{NodeRepository, RepositoryError};
use zefir_domain::{Node, NodeId, NodeName, NodeStatus, NodeTag, Timestamp};

async fn repo() -> (SqliteNodeRepository, SqlitePool) {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    (SqliteNodeRepository::new(pool.clone()), pool)
}

fn node(name: &str, tags: &[&str]) -> Node {
    Node {
        id: NodeId::generate(),
        name: NodeName::new(name).unwrap(),
        tags: tags.iter().map(|t| NodeTag::new(*t).unwrap()).collect(),
        created_at: Timestamp::from_millis(1_000),
    }
}

async fn force_status(pool: &SqlitePool, id: NodeId, status: NodeStatus) {
    sqlx::query("UPDATE nodes SET status = ? WHERE id = ?")
        .bind(status.as_str())
        .bind(id.to_string())
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn inserted_nodes_are_pending_with_their_tags() {
    let (repo, _) = repo().await;
    let edge = node("edge-1", &["prod", "arm64"]);
    repo.insert(&edge).await.unwrap();

    let record = repo.get(edge.id).await.unwrap().unwrap();
    assert_eq!(record.node, edge);
    assert_eq!(
        record.node.tags,
        ["arm64", "prod"]
            .into_iter()
            .map(|t| NodeTag::new(t).unwrap())
            .collect::<BTreeSet<_>>()
    );
    assert_eq!(record.status, NodeStatus::Pending);
    assert_eq!(record.last_seen_at, None);
    assert!(repo.get(NodeId::generate()).await.unwrap().is_none());
}

#[tokio::test]
async fn duplicate_names_conflict() {
    let (repo, _) = repo().await;
    repo.insert(&node("edge-1", &[])).await.unwrap();
    let err = repo.insert(&node("edge-1", &[])).await.unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err}");
}

#[tokio::test]
async fn liveness_follows_the_domain_transitions() {
    for before in NodeStatus::ALL {
        let (repo, pool) = repo().await;
        let edge = node("edge-1", &[]);
        repo.insert(&edge).await.unwrap();
        force_status(&pool, edge.id, before).await;

        let seen = repo
            .record_seen(edge.id, Timestamp::from_millis(5_000))
            .await
            .unwrap();
        assert_eq!(seen, before.connected(), "seen from {before}");
        let record = repo.get(edge.id).await.unwrap().unwrap();
        assert_eq!(record.status, before.connected());
        let expected_seen = (!before.is_revoked()).then_some(Timestamp::from_millis(5_000));
        assert_eq!(record.last_seen_at, expected_seen, "seen from {before}");

        force_status(&pool, edge.id, before).await;
        let closed = repo.record_disconnected(edge.id).await.unwrap();
        assert_eq!(closed, before.disconnected(), "disconnected from {before}");
        let record = repo.get(edge.id).await.unwrap().unwrap();
        assert_eq!(record.status, before.disconnected());
        // Disconnecting keeps the last time the node was heard from.
        assert_eq!(record.last_seen_at, expected_seen);
    }
}

#[tokio::test]
async fn liveness_of_an_unknown_node_is_not_found() {
    let (repo, _) = repo().await;
    let id = NodeId::generate();
    assert!(matches!(
        repo.record_seen(id, Timestamp::EPOCH).await.unwrap_err(),
        RepositoryError::NotFound { entity: "node", .. }
    ));
    assert!(matches!(
        repo.record_disconnected(id).await.unwrap_err(),
        RepositoryError::NotFound { entity: "node", .. }
    ));
}
