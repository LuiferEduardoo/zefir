//! Tests for the enrollment token repository (`cp.db`: `enroll_tokens`) and its
//! atomic redemption with the node insert.
#![cfg(feature = "sqlite")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::time::Duration;

use zefir_adapters::sqlite::{
    self, Schema, SqliteEnrollTokenRepository, SqliteNodeRepository, SqlitePool,
};
use zefir_domain::ports::{EnrollTokenRepository, NodeRepository, RepositoryError};
use zefir_domain::{
    EnrollGrant, EnrollPolicy, EnrollToken, Node, NodeCertificate, NodeId, NodeName, NodeStatus,
    NodeTag, Timestamp,
};

const NOW: Timestamp = Timestamp::from_millis(1_767_225_600_000);

async fn repos() -> (
    SqliteEnrollTokenRepository,
    SqliteNodeRepository,
    SqlitePool,
) {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    (
        SqliteEnrollTokenRepository::new(pool.clone()),
        SqliteNodeRepository::new(pool.clone()),
        pool,
    )
}

fn tags(raw: &[&str]) -> BTreeSet<NodeTag> {
    raw.iter().map(|t| NodeTag::new(*t).unwrap()).collect()
}

fn token(hash_byte: u8, name: Option<&str>, tag_list: &[&str], at: Timestamp) -> EnrollToken {
    EnrollPolicy::default().issue(
        vec![hash_byte; 32],
        EnrollGrant {
            node_name: name.map(|n| NodeName::new(n).unwrap()),
            tags: tags(tag_list),
        },
        None,
        at,
    )
}

fn node(name: &str, tag_list: &[&str]) -> Node {
    Node {
        id: NodeId::generate(),
        name: NodeName::new(name).unwrap(),
        tags: tags(tag_list),
        created_at: NOW,
    }
}

fn certificate(byte: char) -> NodeCertificate {
    NodeCertificate {
        fingerprint: byte.to_string().repeat(64),
        not_after: NOW.saturating_add(Duration::from_hours(720)),
    }
}

fn later(by: Duration) -> Timestamp {
    NOW.saturating_add(by)
}

#[tokio::test]
async fn tokens_are_found_by_hash() {
    let (tokens, _, _) = repos().await;
    let named = token(1, Some("edge-1"), &["prod", "arm64"], NOW);
    let open = token(2, None, &[], later(Duration::from_secs(1)));
    tokens.insert(&named).await.unwrap();
    tokens.insert(&open).await.unwrap();

    assert_eq!(
        tokens.find_by_hash(&[1; 32]).await.unwrap(),
        Some(named.clone())
    );
    assert_eq!(
        tokens.find_by_hash(&[2; 32]).await.unwrap(),
        Some(open.clone())
    );
    assert_eq!(tokens.find_by_hash(&[3; 32]).await.unwrap(), None);
    assert_eq!(
        tokens.list().await.unwrap(),
        vec![open, named],
        "newest first"
    );
}

#[tokio::test]
async fn only_hashes_of_the_expected_length_are_stored_once() {
    let (tokens, _, _) = repos().await;
    tokens.insert(&token(1, None, &[], NOW)).await.unwrap();
    assert!(matches!(
        tokens.insert(&token(1, None, &[], NOW)).await.unwrap_err(),
        RepositoryError::Conflict(_)
    ));
    let mut short = token(2, None, &[], NOW);
    short.token_hash = vec![2; 16];
    assert!(matches!(
        tokens.insert(&short).await.unwrap_err(),
        RepositoryError::Conflict(_)
    ));
}

#[tokio::test]
async fn redemption_marks_the_token_and_records_the_node() {
    let (tokens, nodes, pool) = repos().await;
    let issued = token(1, Some("edge-1"), &["prod"], NOW);
    tokens.insert(&issued).await.unwrap();
    let edge = node("edge-1", &["prod"]);
    let at = later(Duration::from_secs(30));

    tokens
        .redeem(issued.id, &edge, &certificate('a'), at)
        .await
        .unwrap();

    let stored = tokens.find_by_hash(&[1; 32]).await.unwrap().unwrap();
    assert_eq!(stored.used_at, Some(at));
    assert_eq!(stored.node_id, Some(edge.id));
    let record = nodes.get(edge.id).await.unwrap().unwrap();
    assert_eq!(record.node, edge);
    assert_eq!(record.status, NodeStatus::Pending);
    assert_eq!(record.certificate, Some(certificate('a')));
    assert!(!record.local);

    // The token's record outlives the node.
    sqlx::query("DELETE FROM nodes WHERE id = ?")
        .bind(edge.id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    let stored = tokens.find_by_hash(&[1; 32]).await.unwrap().unwrap();
    assert_eq!(stored.used_at, Some(at));
    assert_eq!(stored.node_id, None);
}

async fn node_count(pool: &SqlitePool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM nodes")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn a_token_enrolls_one_node_only() {
    let (tokens, _, pool) = repos().await;
    let issued = token(1, None, &[], NOW);
    tokens.insert(&issued).await.unwrap();
    tokens
        .redeem(issued.id, &node("edge-1", &[]), &certificate('a'), NOW)
        .await
        .unwrap();

    let err = tokens
        .redeem(issued.id, &node("edge-2", &[]), &certificate('b'), NOW)
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err}");
    assert_eq!(
        node_count(&pool).await,
        1,
        "the second node was rolled back"
    );
}

#[tokio::test]
async fn concurrent_redemptions_enroll_one_node() {
    let dir = tempfile::tempdir().unwrap();
    let pool = sqlite::open(&dir.path().join("cp.db"), Schema::Control, 4)
        .await
        .unwrap();
    let tokens = SqliteEnrollTokenRepository::new(pool.clone());
    let issued = token(1, None, &[], NOW);
    tokens.insert(&issued).await.unwrap();

    let attempts = (0..4u8).map(|i| {
        let tokens = tokens.clone();
        let edge = node(&format!("edge-{i}"), &[]);
        let cert = certificate(char::from(b'a' + i));
        async move { tokens.redeem(issued.id, &edge, &cert, NOW).await }
    });
    let results = futures_join(attempts).await;
    assert_eq!(
        results.iter().filter(|r| r.is_ok()).count(),
        1,
        "{results:?}"
    );
    assert_eq!(node_count(&pool).await, 1);
}

async fn futures_join<F, T>(futures: impl Iterator<Item = F>) -> Vec<T>
where
    F: std::future::Future<Output = T> + Send + 'static,
    T: Send + 'static,
{
    let handles: Vec<_> = futures.map(tokio::spawn).collect();
    let mut results = Vec::new();
    for handle in handles {
        results.push(handle.await.unwrap());
    }
    results
}

#[tokio::test]
async fn an_expired_or_unknown_token_enrolls_nothing() {
    let (tokens, _, pool) = repos().await;
    let issued = token(1, None, &[], NOW);
    tokens.insert(&issued).await.unwrap();

    let expiry = issued.expires_at;
    let err = tokens
        .redeem(issued.id, &node("edge-1", &[]), &certificate('a'), expiry)
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err}");

    let unknown = token(2, None, &[], NOW);
    let err = tokens
        .redeem(unknown.id, &node("edge-1", &[]), &certificate('a'), NOW)
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err}");

    assert_eq!(node_count(&pool).await, 0);
    let stored = tokens.find_by_hash(&[1; 32]).await.unwrap().unwrap();
    assert_eq!(stored.used_at, None);
}

#[tokio::test]
async fn a_taken_name_or_certificate_leaves_the_token_unused() {
    let (tokens, nodes, _) = repos().await;
    nodes
        .insert_with_certificate(&node("edge-1", &[]), &certificate('a'))
        .await
        .unwrap();
    let issued = token(1, None, &[], NOW);
    tokens.insert(&issued).await.unwrap();

    for (name, cert) in [("edge-1", 'b'), ("edge-2", 'a')] {
        let err = tokens
            .redeem(issued.id, &node(name, &[]), &certificate(cert), NOW)
            .await
            .unwrap_err();
        assert!(matches!(err, RepositoryError::Conflict(_)), "{err}");
    }
    let stored = tokens.find_by_hash(&[1; 32]).await.unwrap().unwrap();
    assert!(!stored.is_used(), "the token can still be redeemed");
    tokens
        .redeem(issued.id, &node("edge-2", &[]), &certificate('b'), NOW)
        .await
        .unwrap();
}

#[tokio::test]
async fn unused_tokens_can_be_withdrawn_and_expired_ones_pruned() {
    let (tokens, _, _) = repos().await;
    let used = token(1, None, &[], NOW);
    let expired = token(2, None, &[], NOW);
    let fresh = token(3, None, &[], later(Duration::from_hours(1)));
    let withdrawn = token(4, None, &[], NOW);
    for t in [&used, &expired, &fresh, &withdrawn] {
        tokens.insert(t).await.unwrap();
    }
    tokens
        .redeem(used.id, &node("edge-1", &[]), &certificate('a'), NOW)
        .await
        .unwrap();

    assert!(tokens.delete_unused(withdrawn.id).await.unwrap());
    assert!(!tokens.delete_unused(withdrawn.id).await.unwrap());
    assert!(
        !tokens.delete_unused(used.id).await.unwrap(),
        "a used token stays"
    );

    let pruned = tokens
        .delete_expired(later(Duration::from_mins(30)))
        .await
        .unwrap();
    assert_eq!(pruned, 1);
    let left: Vec<_> = tokens
        .list()
        .await
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(left, vec![fresh.id, used.id]);
}
