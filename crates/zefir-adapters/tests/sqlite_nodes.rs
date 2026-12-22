//! Tests for the node repository (`cp.db`: `nodes`, `node_tags`) and the
//! per-node deploy lock.
#![cfg(feature = "sqlite")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;

use zefir_adapters::sqlite::{
    self, Schema, SqliteDeploymentRepository, SqliteNodeRepository, SqlitePool,
    SqliteProjectRepository, SqliteReleaseRepository, SqliteServiceRepository,
};
use zefir_domain::ports::{
    DeploymentRepository, NodeRepository, ProjectRepository, ReleaseRepository, RepositoryError,
    ServiceRepository,
};
use zefir_domain::{
    DeployTrigger, Deployment, DeploymentId, DeploymentStatus, ImageRef, Node, NodeCertificate,
    NodeId, NodeName, NodeStatus, NodeTag, Project, ProjectId, ProjectName, Release, ReleaseId,
    Service, ServiceId, ServiceName, Timestamp,
};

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

#[tokio::test]
async fn remote_nodes_are_not_local_and_have_no_certificate_yet() {
    let (repo, _) = repo().await;
    let edge = node("edge-1", &[]);
    repo.insert(&edge).await.unwrap();
    let record = repo.get(edge.id).await.unwrap().unwrap();
    assert!(!record.local);
    assert_eq!(record.agent_version, None);
    assert_eq!(record.certificate, None);
    assert_eq!(record.previous_certificate, None);
}

#[tokio::test]
async fn certificates_are_read_from_their_columns() {
    let (repo, pool) = repo().await;
    let edge = node("edge-1", &[]);
    repo.insert(&edge).await.unwrap();
    sqlx::query(
        "UPDATE nodes SET cert_fingerprint = 'aa', cert_not_after = 2000, \
         prev_cert_fingerprint = 'bb', prev_cert_not_after = 1500 WHERE id = ?",
    )
    .bind(edge.id.to_string())
    .execute(&pool)
    .await
    .unwrap();
    let record = repo.get(edge.id).await.unwrap().unwrap();
    assert_eq!(
        record.certificate,
        Some(NodeCertificate {
            fingerprint: "aa".to_owned(),
            not_after: Timestamp::from_millis(2_000),
        })
    );
    assert_eq!(
        record.previous_certificate,
        Some(NodeCertificate {
            fingerprint: "bb".to_owned(),
            not_after: Timestamp::from_millis(1_500),
        })
    );

    // A fingerprint without its expiry is a corrupt row.
    sqlx::query("UPDATE nodes SET cert_not_after = NULL WHERE id = ?")
        .bind(edge.id.to_string())
        .execute(&pool)
        .await
        .unwrap();
    assert!(matches!(
        repo.get(edge.id).await.unwrap_err(),
        RepositoryError::Corrupt(_)
    ));
}

#[tokio::test]
async fn certificate_fingerprints_are_unique() {
    let (repo, pool) = repo().await;
    let (a, b) = (node("edge-1", &[]), node("edge-2", &[]));
    repo.insert(&a).await.unwrap();
    repo.insert(&b).await.unwrap();
    let set = |id: NodeId| {
        sqlx::query("UPDATE nodes SET cert_fingerprint = 'aa', cert_not_after = 1 WHERE id = ?")
            .bind(id.to_string())
            .execute(&pool)
    };
    set(a.id).await.unwrap();
    assert!(set(b.id).await.is_err());
}

fn certificate(fingerprint: &str, not_after: i64) -> NodeCertificate {
    NodeCertificate {
        fingerprint: fingerprint.to_owned(),
        not_after: Timestamp::from_millis(not_after),
    }
}

#[tokio::test]
async fn nodes_are_inserted_with_their_certificate_and_found_by_it() {
    let (repo, pool) = repo().await;
    let edge = node("edge-1", &["prod"]);
    repo.insert_with_certificate(&edge, &certificate("aa", 2_000))
        .await
        .unwrap();
    let record = repo.get(edge.id).await.unwrap().unwrap();
    assert_eq!(record.node, edge);
    assert_eq!(record.status, NodeStatus::Pending);
    assert!(!record.local);
    assert_eq!(record.certificate, Some(certificate("aa", 2_000)));
    assert_eq!(record.previous_certificate, None);

    assert_eq!(repo.find_by_fingerprint("aa").await.unwrap(), Some(record));
    assert_eq!(repo.find_by_fingerprint("bb").await.unwrap(), None);
    // The previous certificate identifies the node too.
    sqlx::query(
        "UPDATE nodes SET prev_cert_fingerprint = 'bb', prev_cert_not_after = 1000 WHERE id = ?",
    )
    .bind(edge.id.to_string())
    .execute(&pool)
    .await
    .unwrap();
    let found = repo.find_by_fingerprint("bb").await.unwrap().unwrap();
    assert_eq!(found.node.id, edge.id);

    // Neither the name nor the certificate can be taken twice.
    let err = repo
        .insert_with_certificate(&node("edge-1", &[]), &certificate("cc", 1))
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err}");
    let err = repo
        .insert_with_certificate(&node("edge-2", &[]), &certificate("aa", 1))
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err}");
    assert!(
        repo.get(edge.id).await.unwrap().is_some(),
        "a failed insert leaves nothing behind"
    );
    assert_eq!(repo.list().await.unwrap().len(), 1);
}

#[tokio::test]
async fn tags_are_replaced_except_on_revoked_nodes() {
    let (repo, _) = repo().await;
    let edge = node("edge-1", &["prod", "arm64"]);
    repo.insert(&edge).await.unwrap();
    let wanted: BTreeSet<NodeTag> = ["eu", "prod"]
        .into_iter()
        .map(|t| NodeTag::new(t).unwrap())
        .collect();
    let record = repo.set_tags(edge.id, &wanted).await.unwrap();
    assert_eq!(record.node.tags, wanted);
    assert_eq!(repo.get(edge.id).await.unwrap().unwrap().node.tags, wanted);
    let record = repo.set_tags(edge.id, &BTreeSet::new()).await.unwrap();
    assert!(record.node.tags.is_empty());

    // The local node has tags too.
    let local = repo
        .register_local(&NodeName::new("main").unwrap(), "1.0.0", Timestamp::EPOCH)
        .await
        .unwrap();
    let record = repo.set_tags(local.node.id, &wanted).await.unwrap();
    assert_eq!(record.node.tags, wanted);
    assert!(record.local);

    assert!(matches!(
        repo.set_tags(NodeId::generate(), &wanted)
            .await
            .unwrap_err(),
        RepositoryError::NotFound { .. }
    ));
    repo.revoke(edge.id).await.unwrap();
    assert!(matches!(
        repo.set_tags(edge.id, &wanted).await.unwrap_err(),
        RepositoryError::Conflict(_)
    ));
    assert!(
        repo.get(edge.id)
            .await
            .unwrap()
            .unwrap()
            .node
            .tags
            .is_empty()
    );
}

#[tokio::test]
async fn revoking_is_terminal_and_spares_the_local_node() {
    let (repo, _) = repo().await;
    let edge = node("edge-1", &[]);
    repo.insert_with_certificate(&edge, &certificate("aa", 2_000))
        .await
        .unwrap();
    repo.record_seen(edge.id, Timestamp::from_millis(1_500))
        .await
        .unwrap();

    assert!(repo.revoke(edge.id).await.unwrap());
    assert!(!repo.revoke(edge.id).await.unwrap(), "already revoked");
    let record = repo.get(edge.id).await.unwrap().unwrap();
    assert_eq!(record.status, NodeStatus::Revoked);
    assert_eq!(
        repo.record_seen(edge.id, Timestamp::from_millis(1_600))
            .await
            .unwrap(),
        NodeStatus::Revoked
    );

    let local = repo
        .register_local(&NodeName::new("main").unwrap(), "1.0.0", Timestamp::EPOCH)
        .await
        .unwrap();
    assert!(matches!(
        repo.revoke(local.node.id).await.unwrap_err(),
        RepositoryError::Conflict(_)
    ));
    assert!(matches!(
        repo.revoke(NodeId::generate()).await.unwrap_err(),
        RepositoryError::NotFound { .. }
    ));
}

#[tokio::test]
async fn a_renewed_certificate_keeps_the_previous_one() {
    let (repo, _) = repo().await;
    let edge = node("edge-1", &[]);
    repo.insert_with_certificate(&edge, &certificate("aa", 2_000))
        .await
        .unwrap();
    repo.renew_certificate(edge.id, &certificate("bb", 3_000))
        .await
        .unwrap();
    let record = repo.get(edge.id).await.unwrap().unwrap();
    assert_eq!(record.certificate, Some(certificate("bb", 3_000)));
    assert_eq!(record.previous_certificate, Some(certificate("aa", 2_000)));
    assert_eq!(
        repo.find_by_fingerprint("aa")
            .await
            .unwrap()
            .unwrap()
            .node
            .id,
        edge.id
    );

    // A second renewal drops the oldest certificate.
    repo.renew_certificate(edge.id, &certificate("cc", 4_000))
        .await
        .unwrap();
    let record = repo.get(edge.id).await.unwrap().unwrap();
    assert_eq!(record.certificate, Some(certificate("cc", 4_000)));
    assert_eq!(record.previous_certificate, Some(certificate("bb", 3_000)));
    assert_eq!(repo.find_by_fingerprint("aa").await.unwrap(), None);

    // A certificate of another node is refused.
    let other = node("edge-2", &[]);
    repo.insert_with_certificate(&other, &certificate("dd", 2_000))
        .await
        .unwrap();
    assert!(matches!(
        repo.renew_certificate(other.id, &certificate("cc", 5_000))
            .await
            .unwrap_err(),
        RepositoryError::Conflict(_)
    ));

    // Revoked, local and unknown nodes get none.
    repo.revoke(edge.id).await.unwrap();
    assert!(matches!(
        repo.renew_certificate(edge.id, &certificate("ee", 5_000))
            .await
            .unwrap_err(),
        RepositoryError::Conflict(_)
    ));
    let local = repo
        .register_local(&NodeName::new("main").unwrap(), "1.0.0", Timestamp::EPOCH)
        .await
        .unwrap();
    assert!(matches!(
        repo.renew_certificate(local.node.id, &certificate("ff", 5_000))
            .await
            .unwrap_err(),
        RepositoryError::Conflict(_)
    ));
    assert!(matches!(
        repo.renew_certificate(NodeId::generate(), &certificate("gg", 5_000))
            .await
            .unwrap_err(),
        RepositoryError::NotFound { .. }
    ));
}

#[tokio::test]
async fn a_fingerprint_claimed_by_two_nodes_is_corrupt() {
    let (repo, pool) = repo().await;
    let (a, b) = (node("edge-1", &[]), node("edge-2", &[]));
    repo.insert_with_certificate(&a, &certificate("aa", 2_000))
        .await
        .unwrap();
    repo.insert(&b).await.unwrap();
    sqlx::query(
        "UPDATE nodes SET prev_cert_fingerprint = 'aa', prev_cert_not_after = 1000 WHERE id = ?",
    )
    .bind(b.id.to_string())
    .execute(&pool)
    .await
    .unwrap();
    assert!(matches!(
        repo.find_by_fingerprint("aa").await.unwrap_err(),
        RepositoryError::Corrupt(_)
    ));
}

#[tokio::test]
async fn nodes_are_listed_by_name() {
    let (repo, _) = repo().await;
    assert_eq!(repo.list().await.unwrap().len(), 0);
    for name in ["edge-2", "edge-1"] {
        repo.insert(&node(name, &[])).await.unwrap();
    }
    let local = repo
        .register_local(&NodeName::new("cp").unwrap(), "0.1.0", Timestamp::EPOCH)
        .await
        .unwrap();
    let listed = repo.list().await.unwrap();
    let names: Vec<_> = listed.iter().map(|r| r.node.name.as_str()).collect();
    assert_eq!(names, ["cp", "edge-1", "edge-2"]);
    assert_eq!(listed[0], local);
}

#[tokio::test]
async fn agent_versions_are_recorded() {
    let (repo, _) = repo().await;
    let edge = node("edge-1", &[]);
    repo.insert(&edge).await.unwrap();
    repo.record_version(edge.id, "0.3.1").await.unwrap();
    let record = repo.get(edge.id).await.unwrap().unwrap();
    assert_eq!(record.agent_version.as_deref(), Some("0.3.1"));
    assert!(matches!(
        repo.record_version(NodeId::generate(), "0.3.1")
            .await
            .unwrap_err(),
        RepositoryError::NotFound { entity: "node", .. }
    ));
}

#[tokio::test]
async fn resetting_marks_only_online_nodes_offline() {
    let (repo, pool) = repo().await;
    let mut ids = Vec::new();
    for (i, status) in NodeStatus::ALL.into_iter().enumerate() {
        let n = node(&format!("edge-{i}"), &[]);
        repo.insert(&n).await.unwrap();
        force_status(&pool, n.id, status).await;
        ids.push((n.id, status));
    }
    assert_eq!(repo.reset_online().await.unwrap(), 1);
    for (id, before) in ids {
        let after = repo.get(id).await.unwrap().unwrap().status;
        let expected = if before.is_online() {
            NodeStatus::Offline
        } else {
            before
        };
        assert_eq!(after, expected, "from {before}");
    }
    assert_eq!(repo.reset_online().await.unwrap(), 0);
}

#[tokio::test]
async fn the_local_node_is_registered_once_and_renamed() {
    let (repo, _) = repo().await;
    let first = repo
        .register_local(
            &NodeName::new("local").unwrap(),
            "0.1.0",
            Timestamp::from_millis(10),
        )
        .await
        .unwrap();
    assert!(first.local);
    assert_eq!(first.node.name.as_str(), "local");
    assert_eq!(first.status, NodeStatus::Online);
    assert_eq!(first.last_seen_at, Some(Timestamp::from_millis(10)));
    assert_eq!(first.agent_version.as_deref(), Some("0.1.0"));
    assert_eq!(first.node.created_at, Timestamp::from_millis(10));
    assert_eq!(first.certificate, None);

    repo.reset_online().await.unwrap();
    let again = repo
        .register_local(
            &NodeName::new("main").unwrap(),
            "0.2.0",
            Timestamp::from_millis(20),
        )
        .await
        .unwrap();
    assert_eq!(again.node.id, first.node.id);
    assert_eq!(again.node.name.as_str(), "main");
    assert_eq!(again.node.created_at, first.node.created_at);
    assert_eq!(again.status, NodeStatus::Online);
    assert_eq!(again.last_seen_at, Some(Timestamp::from_millis(20)));
    assert_eq!(again.agent_version.as_deref(), Some("0.2.0"));
}

#[tokio::test]
async fn the_local_node_cannot_take_a_remote_name() {
    let (repo, _) = repo().await;
    repo.insert(&node("edge-1", &[])).await.unwrap();
    let err = repo
        .register_local(&NodeName::new("edge-1").unwrap(), "0.1.0", Timestamp::EPOCH)
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err}");
}

#[tokio::test]
async fn at_most_one_node_is_local() {
    let (repo, pool) = repo().await;
    let local = repo
        .register_local(&NodeName::new("local").unwrap(), "0.1.0", Timestamp::EPOCH)
        .await
        .unwrap();
    let edge = node("edge-1", &[]);
    repo.insert(&edge).await.unwrap();
    let promoted = sqlx::query("UPDATE nodes SET local = 1 WHERE id = ?")
        .bind(edge.id.to_string())
        .execute(&pool)
        .await;
    assert!(promoted.is_err());
    assert!(repo.get(local.node.id).await.unwrap().unwrap().local);
}

/// A service with one release, for deployment tests.
async fn service_release(pool: &SqlitePool) -> Release {
    let project = Project::new(
        ProjectId::generate(),
        ProjectName::new("shop").unwrap(),
        Timestamp::EPOCH,
    );
    SqliteProjectRepository::new(pool.clone())
        .insert(&project)
        .await
        .unwrap();
    let service = Service::new(
        ServiceId::generate(),
        project.id,
        ServiceName::new("api").unwrap(),
        ImageRef::new("traefik/whoami").unwrap(),
        Timestamp::EPOCH,
    );
    SqliteServiceRepository::new(pool.clone())
        .insert(&service)
        .await
        .unwrap();
    let release = Release::new(
        ReleaseId::generate(),
        service.id,
        service.image.clone(),
        Timestamp::EPOCH,
    );
    SqliteReleaseRepository::new(pool.clone())
        .insert(&release)
        .await
        .unwrap();
    release
}

fn deployment(release: &Release, node: Option<NodeId>, status: DeploymentStatus) -> Deployment {
    Deployment {
        id: DeploymentId::generate(),
        service_id: release.service_id,
        release_id: release.id,
        node_id: node,
        rollout_id: None,
        status,
        trigger: DeployTrigger::Manual,
        started_at: Timestamp::EPOCH,
        finished_at: None,
        error: None,
    }
}

#[tokio::test]
async fn the_local_node_adopts_deployments_without_a_node() {
    let (repo, pool) = repo().await;
    let deployments = SqliteDeploymentRepository::new(pool.clone());
    let release = service_release(&pool).await;
    let edge = node("edge-1", &[]);
    repo.insert(&edge).await.unwrap();
    let old = deployment(&release, None, DeploymentStatus::Succeeded);
    let remote = deployment(&release, Some(edge.id), DeploymentStatus::Succeeded);
    deployments.insert(&old).await.unwrap();
    deployments.insert(&remote).await.unwrap();
    assert_eq!(
        deployments.get(old.id).await.unwrap().unwrap().node_id,
        None
    );

    let local = repo
        .register_local(&NodeName::new("local").unwrap(), "0.1.0", Timestamp::EPOCH)
        .await
        .unwrap();
    assert_eq!(
        deployments.get(old.id).await.unwrap().unwrap().node_id,
        Some(local.node.id)
    );
    assert_eq!(
        deployments.get(remote.id).await.unwrap().unwrap().node_id,
        Some(edge.id)
    );
}

#[tokio::test]
async fn the_deploy_lock_is_per_service_and_node() {
    let (repo, pool) = repo().await;
    let deployments = SqliteDeploymentRepository::new(pool.clone());
    let release = service_release(&pool).await;
    let (a, b) = (node("edge-1", &[]), node("edge-2", &[]));
    repo.insert(&a).await.unwrap();
    repo.insert(&b).await.unwrap();

    deployments
        .insert(&deployment(&release, Some(a.id), DeploymentStatus::Queued))
        .await
        .unwrap();
    // Another node may deploy the same service at once...
    deployments
        .insert(&deployment(&release, Some(b.id), DeploymentStatus::Queued))
        .await
        .unwrap();
    // ...the same node may not.
    let err = deployments
        .insert(&deployment(&release, Some(a.id), DeploymentStatus::Queued))
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err}");

    // Deployments without a node still share one lock per service.
    deployments
        .insert(&deployment(&release, None, DeploymentStatus::Pulling))
        .await
        .unwrap();
    let err = deployments
        .insert(&deployment(&release, None, DeploymentStatus::Queued))
        .await
        .unwrap_err();
    assert!(matches!(err, RepositoryError::Conflict(_)), "{err}");
}
