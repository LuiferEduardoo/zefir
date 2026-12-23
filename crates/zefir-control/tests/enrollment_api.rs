//! Node enrollment tokens and revocation through the HTTP API: one-time
//! display, the CA fingerprint and install command, scopes, validation and
//! the audit log.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use http_body_util::BodyExt as _;
use serde_json::{Value, json};
use tower::ServiceExt as _;
use zefir_adapters::crypto::{Argon2idHasher, MasterKey, XChaChaCipher};
use zefir_adapters::pki::CertificateAuthority;
use zefir_adapters::sqlite::{
    self, Schema, SqliteApiTokenRepository, SqliteAuditRepository, SqliteDeploymentRepository,
    SqliteDomainRepository, SqliteEnrollTokenRepository, SqliteNodeRepository,
    SqliteProjectRepository, SqliteReleaseRepository, SqliteSecretRepository,
    SqliteServiceRepository, SqliteSessionRepository, SqliteUserRepository,
    SqliteWebhookRepository,
};
use zefir_control::app::{ControlOptions, ControlPlane, EnrollmentPorts, NewToken, Repositories};
use zefir_control::http::router;
use zefir_control::tokens::hash_token;
use zefir_domain::ports::{EnrollTokenRepository as _, ManualClock, NodeRepository as _};
use zefir_domain::{Node, NodeCertificate, NodeId, NodeName, Scope, Timestamp};

const NOW: i64 = 1_800_000_000_000;

struct Harness {
    app: Arc<ControlPlane>,
    router: Router,
    nodes: Arc<SqliteNodeRepository>,
    enroll_tokens: Arc<SqliteEnrollTokenRepository>,
    ca: Option<Arc<CertificateAuthority>>,
    clock: Arc<ManualClock>,
    admin: String,
}

async fn harness(enrollment: bool) -> Harness {
    harness_with(enrollment, None).await
}

/// A harness whose dashboard is served at `public_url`.
async fn harness_with(enrollment: bool, public_url: Option<&str>) -> Harness {
    let pool = sqlite::open_in_memory(Schema::Control).await.unwrap();
    let nodes = Arc::new(SqliteNodeRepository::new(pool.clone()));
    let repos = Repositories {
        projects: Arc::new(SqliteProjectRepository::new(pool.clone())),
        services: Arc::new(SqliteServiceRepository::new(pool.clone())),
        domains: Arc::new(SqliteDomainRepository::new(pool.clone())),
        secrets: Arc::new(SqliteSecretRepository::new(pool.clone())),
        registries: Arc::new(
            zefir_adapters::sqlite::SqliteRegistryCredentialRepository::new(pool.clone()),
        ),
        releases: Arc::new(SqliteReleaseRepository::new(pool.clone())),
        deployments: Arc::new(SqliteDeploymentRepository::new(pool.clone())),
        tokens: Arc::new(SqliteApiTokenRepository::new(pool.clone())),
        webhooks: Arc::new(SqliteWebhookRepository::new(pool.clone())),
        users: Arc::new(SqliteUserRepository::new(pool.clone())),
        sessions: Arc::new(SqliteSessionRepository::new(pool.clone())),
        audit: Arc::new(SqliteAuditRepository::new(pool.clone())),
        nodes: nodes.clone(),
    };
    let clock = Arc::new(ManualClock::new(Timestamp::from_millis(NOW)));
    let enroll_tokens = Arc::new(SqliteEnrollTokenRepository::new(pool.clone()));
    let mut app = ControlPlane::new(
        repos,
        Arc::new(XChaChaCipher::new(MasterKey::generate().unwrap())),
        Arc::new(Argon2idHasher::with_params(8, 1, 1).unwrap()),
        clock.clone(),
        ControlOptions::default(),
    );
    let ca = enrollment
        .then(|| Arc::new(CertificateAuthority::generate(Timestamp::from_millis(NOW)).unwrap()));
    if let Some(ca) = &ca {
        app = app.with_enrollment(EnrollmentPorts {
            tokens: enroll_tokens.clone(),
            issuer: ca.clone(),
            grpc_url: Some("https://cp.example:8444".to_owned()),
            public_url: public_url.map(str::to_owned),
            policy: zefir_domain::EnrollPolicy::default(),
        });
    }
    let app = Arc::new(app);
    let (_, admin) = app
        .create_token(NewToken {
            name: "admin".to_owned(),
            scopes: BTreeSet::from([Scope::Admin]),
            ttl: None,
            user_id: None,
        })
        .await
        .unwrap();
    Harness {
        router: router(app.clone()),
        app,
        nodes,
        enroll_tokens,
        ca,
        clock,
        admin: admin.to_string(),
    }
}

impl Harness {
    async fn call_as(
        &self,
        token: &str,
        method: &str,
        uri: &str,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let request = Request::builder()
            .method(method)
            .uri(format!("/api/v1{uri}"))
            .header(header::AUTHORIZATION, format!("Bearer {token}"));
        let request = match body {
            Some(body) => request
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(body.to_string())),
            None => request.body(Body::empty()),
        }
        .unwrap();
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn call(&self, method: &str, uri: &str, body: Option<Value>) -> (StatusCode, Value) {
        self.call_as(&self.admin, method, uri, body).await
    }

    async fn actions(&self) -> Vec<(String, Option<u16>)> {
        self.app
            .audit_log(100, None)
            .await
            .unwrap()
            .into_iter()
            .rev()
            .map(|entry| (entry.action, entry.status))
            .collect()
    }

    async fn remote_node(&self, name: &str) -> Node {
        let node = Node {
            id: NodeId::generate(),
            name: NodeName::new(name).unwrap(),
            tags: BTreeSet::new(),
            created_at: Timestamp::from_millis(NOW),
        };
        self.nodes
            .insert_with_certificate(
                &node,
                &NodeCertificate {
                    fingerprint: format!("{name}-fingerprint"),
                    not_after: Timestamp::from_millis(NOW * 2),
                },
            )
            .await
            .unwrap();
        node
    }
}

#[tokio::test]
async fn the_install_command_runs_install_sh_from_the_public_url() {
    let h = harness_with(true, Some("https://zefir.example.com")).await;
    let (status, created) = h.call("POST", "/nodes/enroll-tokens", None).await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let token = created["token"].as_str().unwrap();
    let ca = h.ca.as_ref().unwrap().fingerprint();
    // The token travels in the environment, not on a command line.
    assert_eq!(
        created["install_command"],
        format!(
            "curl -fsSL https://zefir.example.com/install.sh | ZEFIR_ENROLL_TOKEN={token} \
             sh -s -- --cp https://cp.example:8444 --ca-sha256 {ca}"
        )
    );
}

#[tokio::test]
async fn an_enroll_token_is_shown_once_with_the_install_command() {
    let h = harness(true).await;
    let (status, created) = h
        .call(
            "POST",
            "/nodes/enroll-tokens",
            Some(json!({ "name": "edge-1", "tags": ["prod"], "ttl_secs": 600 })),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let token = created["token"].as_str().unwrap();
    assert!(token.starts_with("zfe_"), "{token}");
    let ca = h.ca.as_ref().unwrap().fingerprint();
    assert_eq!(created["ca_sha256"], ca);
    assert_eq!(created["grpc_url"], "https://cp.example:8444");
    assert_eq!(
        created["install_command"],
        format!("zefir-agent enroll --cp https://cp.example:8444 --token {token} --ca-sha256 {ca}")
    );
    assert_eq!(created["node_name"], "edge-1");
    assert_eq!(created["tags"], json!(["prod"]));
    assert_eq!(created["expires_at"], NOW + 600_000);
    assert_eq!(created["used_at"], Value::Null);

    // Only the hash is stored.
    let stored = h
        .enroll_tokens
        .find_by_hash(&hash_token(token))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(stored.id.to_string(), created["id"].as_str().unwrap());

    // The listing never shows it again.
    let (status, list) = h.call("GET", "/nodes/enroll-tokens", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert!(!list.to_string().contains(token));
    assert!(list[0].get("token").is_none());
    assert!(list[0].get("token_hash").is_none());

    // Without a body the agent chooses the name and tags.
    let (status, open) = h.call("POST", "/nodes/enroll-tokens", None).await;
    assert_eq!(status, StatusCode::CREATED, "{open}");
    assert_eq!(open["node_name"], Value::Null);
    assert_eq!(open["expires_at"], NOW + 900_000, "15 minutes by default");

    // The audit log records the creation, never the token.
    let actions = h.actions().await;
    assert_eq!(
        actions,
        [
            ("enroll_token.create".to_owned(), Some(201)),
            ("enroll_token.create".to_owned(), Some(201)),
        ]
    );
    let audit = h.app.audit_log(100, None).await.unwrap();
    assert!(audit.iter().all(|entry| !entry.details.contains(token)));
}

#[tokio::test]
async fn enroll_tokens_are_validated_withdrawn_and_admin_only() {
    let h = harness(true).await;
    for body in [
        json!({ "ttl_secs": 30 }),
        json!({ "ttl_secs": 90_000 }),
        json!({ "name": "Not A Name" }),
        json!({ "tags": ["bad tag"] }),
        json!({ "token": "mine" }),
    ] {
        let (status, _) = h
            .call("POST", "/nodes/enroll-tokens", Some(body.clone()))
            .await;
        assert!(status.is_client_error(), "{body}: {status}");
    }
    h.remote_node("edge-1").await;
    let (status, body) = h
        .call(
            "POST",
            "/nodes/enroll-tokens",
            Some(json!({ "name": "edge-1" })),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");

    let (_, created) = h.call("POST", "/nodes/enroll-tokens", None).await;
    let id = created["id"].as_str().unwrap();
    let uri = format!("/nodes/enroll-tokens/{id}");
    assert_eq!(h.call("DELETE", &uri, None).await.0, StatusCode::NO_CONTENT);
    assert_eq!(h.call("DELETE", &uri, None).await.0, StatusCode::NOT_FOUND);
    assert_eq!(
        h.call("DELETE", "/nodes/enroll-tokens/nope", None).await.0,
        StatusCode::BAD_REQUEST
    );

    let (_, deployer) = h
        .app
        .create_token(NewToken {
            name: "ci".to_owned(),
            scopes: BTreeSet::from([Scope::Deploy]),
            ttl: None,
            user_id: None,
        })
        .await
        .unwrap();
    let (status, _) = h
        .call_as(&deployer, "POST", "/nodes/enroll-tokens", None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = h
        .call_as(&deployer, "GET", "/nodes/enroll-tokens", None)
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn enrollment_needs_the_grpc_listener() {
    let h = harness(false).await;
    let (status, body) = h.call("POST", "/nodes/enroll-tokens", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert!(body["error"].as_str().unwrap().contains("[grpc]"), "{body}");
    assert_eq!(h.app.purge_enroll_tokens().await.unwrap(), 0);
}

#[tokio::test]
async fn nodes_are_revoked_and_audited() {
    let h = harness(true).await;
    let node = h.remote_node("edge-1").await;
    let (status, body) = h.call("DELETE", "/nodes/edge-1", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "revoked");
    assert_eq!(body["id"], node.id.to_string());
    assert_eq!(body["cert_fingerprint"], "edge-1-fingerprint");
    assert!(
        h.nodes
            .get(node.id)
            .await
            .unwrap()
            .unwrap()
            .status
            .is_revoked()
    );

    assert_eq!(
        h.call("DELETE", "/nodes/edge-9", None).await.0,
        StatusCode::NOT_FOUND
    );
    h.nodes
        .register_local(
            &NodeName::new("main").unwrap(),
            "1.0.0",
            Timestamp::from_millis(NOW),
        )
        .await
        .unwrap();
    assert_eq!(
        h.call("DELETE", "/nodes/main", None).await.0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        h.actions().await,
        [
            ("node.revoke".to_owned(), Some(200)),
            ("node.revoke".to_owned(), Some(404)),
            ("node.revoke".to_owned(), Some(409)),
        ]
    );
}

#[tokio::test]
async fn expired_unused_tokens_are_purged() {
    let h = harness(true).await;
    let (_, created) = h
        .call(
            "POST",
            "/nodes/enroll-tokens",
            Some(json!({ "ttl_secs": 60 })),
        )
        .await;
    assert_eq!(h.app.purge_enroll_tokens().await.unwrap(), 0, "still valid");
    h.clock.advance(std::time::Duration::from_secs(61));
    assert_eq!(h.app.purge_enroll_tokens().await.unwrap(), 1);
    let token = created["token"].as_str().unwrap();
    assert!(
        h.enroll_tokens
            .find_by_hash(&hash_token(token))
            .await
            .unwrap()
            .is_none()
    );
}
