//! Tests for the fleet's internal CA: generation and reloading, node
//! certificates issued from a CSR, the Control Plane's server certificate,
//! and a mutual TLS handshake between both through the `tls` configurations
//! (including the hybrid post-quantum key exchange it negotiates).
//! Every key and certificate is generated in-test; none is committed.
#![cfg(feature = "pki")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rcgen::{BasicConstraints, CertificateParams, IsCa, KeyPair, SanType};
use x509_parser::extensions::GeneralName;
use x509_parser::prelude::{FromDer as _, X509Certificate};
use zefir_adapters::clock::SystemClock;
use zefir_adapters::pki::{
    self, CA_COMMON_NAME, CA_LIFETIME, CertificateAuthority, PkiError, node_csr,
};
use zefir_adapters::tls::rustls::crypto::{SupportedKxGroup, aws_lc_rs};
use zefir_adapters::tls::rustls::pki_types::pem::PemObject as _;
use zefir_adapters::tls::rustls::pki_types::{CertificateDer, ServerName};
use zefir_adapters::tls::rustls::sign::SingleCertAndKey;
use zefir_adapters::tls::rustls::version::TLS13;
use zefir_adapters::tls::rustls::{
    ClientConfig, ClientConnection, NamedGroup, ProtocolVersion, ServerConfig, ServerConnection,
};
use zefir_adapters::tls::{self, TlsFiles};
use zefir_domain::ports::{CertificateIssuer, Clock as _, IssueError};
use zefir_domain::{CertificatePolicy, NodeId, NodeName, Timestamp, Validity};

/// 2026-01-01T00:00:00Z.
const NOW: Timestamp = Timestamp::from_millis(1_767_225_600_000);

fn der(pem: &str) -> CertificateDer<'static> {
    CertificateDer::from_pem_slice(pem.as_bytes()).unwrap()
}

fn parsed<'a>(der: &'a CertificateDer<'_>) -> X509Certificate<'a> {
    X509Certificate::from_der(der.as_ref()).unwrap().1
}

fn common_name(cert: &X509Certificate<'_>) -> String {
    cert.subject()
        .iter_common_name()
        .next()
        .unwrap()
        .as_str()
        .unwrap()
        .to_owned()
}

fn uris(cert: &X509Certificate<'_>) -> Vec<String> {
    cert.subject_alternative_name()
        .unwrap()
        .map(|san| {
            san.value
                .general_names
                .iter()
                .map(|name| match name {
                    GeneralName::URI(uri) => (*uri).to_owned(),
                    other => format!("other: {other:?}"),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn name(raw: &str) -> NodeName {
    NodeName::new(raw).unwrap()
}

/// 30-day validity issued at `NOW` (whole seconds, as certificates carry).
fn validity() -> Validity {
    CertificatePolicy::default().validity(NOW)
}

#[test]
fn a_generated_ca_is_a_ca_with_a_ten_year_lifetime() {
    let ca = CertificateAuthority::generate(NOW).unwrap();
    let der = der(ca.certificate_pem());
    let cert = parsed(&der);
    assert!(cert.is_ca());
    assert_eq!(common_name(&cert), CA_COMMON_NAME);
    assert_eq!(ca.fingerprint(), tls::fingerprint(&der));
    assert_eq!(ca.fingerprint().len(), 64);
    assert_eq!(
        ca.validity(),
        Validity {
            not_before: NOW,
            not_after: NOW.saturating_add(CA_LIFETIME),
        }
    );
    assert_eq!(ca.ca_fingerprint(), ca.fingerprint());
    assert_eq!(ca.ca_certificate_pem(), ca.certificate_pem());

    let other = CertificateAuthority::generate(NOW).unwrap();
    assert_ne!(
        other.fingerprint(),
        ca.fingerprint(),
        "a fresh key each time"
    );
}

#[test]
fn a_ca_reloads_from_its_pem_files() {
    let ca = CertificateAuthority::generate(NOW).unwrap();
    let reloaded = CertificateAuthority::from_pem(ca.certificate_pem(), &ca.key_pem()).unwrap();
    assert_eq!(reloaded.fingerprint(), ca.fingerprint());
    assert_eq!(reloaded.validity(), ca.validity());
    assert_eq!(*reloaded.key_pem(), *ca.key_pem());

    // A certificate issued by the reloaded CA chains to the original one.
    let csr = node_csr(&name("edge-1")).unwrap();
    let issued = reloaded
        .issue_node_certificate(
            NodeId::generate(),
            &name("edge-1"),
            &csr.csr_pem,
            validity(),
        )
        .unwrap();
    let ca_der = der(ca.certificate_pem());
    let ca_cert = parsed(&ca_der);
    let leaf_der = der(&issued.pem);
    parsed(&leaf_der)
        .verify_signature(Some(ca_cert.public_key()))
        .unwrap();
}

#[test]
fn a_stored_ca_must_be_a_ca_with_its_own_key() {
    let ca = CertificateAuthority::generate(NOW).unwrap();
    let other = CertificateAuthority::generate(NOW).unwrap();
    assert!(matches!(
        CertificateAuthority::from_pem(ca.certificate_pem(), &other.key_pem()).unwrap_err(),
        PkiError::KeyMismatch
    ));

    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["edge".to_owned()])
        .unwrap()
        .self_signed(&key)
        .unwrap();
    assert!(matches!(
        CertificateAuthority::from_pem(&leaf.pem(), &key.serialize_pem()).unwrap_err(),
        PkiError::Certificate(_)
    ));

    let err = CertificateAuthority::from_pem(ca.certificate_pem(), "not a key").unwrap_err();
    assert!(matches!(err, PkiError::Crypto(_)), "{err}");
}

#[test]
fn node_certificates_carry_the_control_plane_identity() {
    let ca = CertificateAuthority::generate(NOW).unwrap();
    let id = NodeId::generate();
    let csr = node_csr(&name("edge-1")).unwrap();
    assert!(csr.csr_pem.contains("CERTIFICATE REQUEST"));
    assert!(csr.key_pem.contains("PRIVATE KEY"));

    let issued = ca
        .issue_node_certificate(id, &name("edge-1"), &csr.csr_pem, validity())
        .unwrap();
    let leaf_der = der(&issued.pem);
    let cert = parsed(&leaf_der);
    assert_eq!(common_name(&cert), "edge-1");
    assert_eq!(uris(&cert), vec![pki::node_uri(id)]);
    assert_eq!(pki::node_uri(id), format!("urn:zefir:node:{id}"));
    assert!(!cert.is_ca());
    let eku = cert.extended_key_usage().unwrap().unwrap().value;
    assert!(eku.client_auth);
    assert!(!eku.server_auth);

    // The certificate holds the CSR's key: the one the node kept.
    let key = KeyPair::from_pem(&csr.key_pem).unwrap();
    assert_eq!(
        rcgen::PublicKeyData::der_bytes(&key),
        cert.public_key().subject_public_key.data.as_ref()
    );

    assert_eq!(issued.fingerprint, tls::fingerprint(&leaf_der));
    assert_eq!(issued.validity, validity());
    assert_eq!(issued.identity().fingerprint, issued.fingerprint);
    assert_eq!(
        issued.identity().not_after,
        NOW.saturating_add(Duration::from_hours(720))
    );

    let again = ca
        .issue_node_certificate(id, &name("edge-1"), &csr.csr_pem, validity())
        .unwrap();
    assert_ne!(
        again.fingerprint, issued.fingerprint,
        "random serial numbers: re-issuing never yields the same certificate"
    );
}

#[test]
fn only_the_public_key_of_a_csr_is_used() {
    let ca = CertificateAuthority::generate(NOW).unwrap();
    // A CSR asking to be a CA for another name.
    let key = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256).unwrap();
    let mut params = CertificateParams::new(vec!["control-plane.example".to_owned()]).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params
        .subject_alt_names
        .push(SanType::URI("urn:zefir:node:other".try_into().unwrap()));
    let csr = params.serialize_request(&key).unwrap().pem().unwrap();

    let id = NodeId::generate();
    let issued = ca
        .issue_node_certificate(id, &name("edge-1"), &csr, validity())
        .unwrap();
    let leaf_der = der(&issued.pem);
    let cert = parsed(&leaf_der);
    assert!(!cert.is_ca());
    assert_eq!(common_name(&cert), "edge-1");
    assert_eq!(uris(&cert), vec![pki::node_uri(id)]);
}

#[test]
fn unusable_csrs_are_refused() {
    let ca = CertificateAuthority::generate(NOW).unwrap();
    let id = NodeId::generate();
    let issue = |csr: &str| {
        ca.issue_node_certificate(id, &name("edge-1"), csr, validity())
            .unwrap_err()
    };

    assert!(matches!(issue("garbage"), IssueError::InvalidRequest(_)));

    // Other key types.
    for algorithm in [&rcgen::PKCS_ED25519, &rcgen::PKCS_ECDSA_P384_SHA384] {
        let key = KeyPair::generate_for(algorithm).unwrap();
        let csr = CertificateParams::default()
            .serialize_request(&key)
            .unwrap()
            .pem()
            .unwrap();
        let err = issue(&csr);
        assert!(
            matches!(&err, IssueError::InvalidRequest(reason) if reason.contains("P-256")),
            "{err}"
        );
    }

    // A CSR whose signature does not verify (no proof of possession): one
    // base64 character of the signature, near the end, is changed.
    let csr = node_csr(&name("edge-1")).unwrap().csr_pem;
    let body_end = csr.find("-----END").unwrap();
    let position = csr[..body_end]
        .char_indices()
        .rev()
        .filter(|(_, c)| c.is_ascii_alphanumeric())
        .nth(8)
        .unwrap()
        .0;
    let replacement = if &csr[position..=position] == "A" {
        "B"
    } else {
        "A"
    };
    let mut forged = csr.clone();
    forged.replace_range(position..=position, replacement);
    assert!(matches!(issue(&forged), IssueError::InvalidRequest(_)));
}

#[test]
fn certificates_never_outlive_the_ca() {
    let ca = CertificateAuthority::generate(NOW).unwrap();
    let long = Validity {
        not_before: NOW,
        not_after: NOW.saturating_add(CA_LIFETIME + Duration::from_hours(24)),
    };
    let csr = node_csr(&name("edge-1")).unwrap();
    let issued = ca
        .issue_node_certificate(NodeId::generate(), &name("edge-1"), &csr.csr_pem, long)
        .unwrap();
    assert_eq!(issued.validity.not_after, ca.validity().not_after);
}

#[test]
fn debug_output_never_shows_private_keys() {
    let ca = CertificateAuthority::generate(NOW).unwrap();
    let csr = node_csr(&name("edge-1")).unwrap();
    let server = ca
        .issue_server_certificate(&["localhost".to_owned()], validity())
        .unwrap();
    for debug in [format!("{ca:?}"), format!("{csr:?}"), format!("{server:?}")] {
        assert!(!debug.contains("PRIVATE KEY"), "{debug}");
    }
    assert!(server.key_pem.contains("PRIVATE KEY"));
    assert!(matches!(
        ca.issue_server_certificate(&[], validity()).unwrap_err(),
        PkiError::Crypto(_)
    ));
}

// ---------------------------------------------------------------------------
// Mutual TLS with the issued material
// ---------------------------------------------------------------------------

/// rustls checks validity on the system clock: certificates used in a
/// handshake are issued now.
fn present() -> Timestamp {
    SystemClock.now()
}

struct Dir(tempfile::TempDir);

impl Dir {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn write(&self, file: &str, contents: &str) -> PathBuf {
        let path = self.0.path().join(file);
        std::fs::write(&path, contents).unwrap();
        set_private(&path);
        path
    }
}

#[cfg(unix)]
fn set_private(path: &Path) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[cfg(not(unix))]
fn set_private(_path: &Path) {}

/// The Control Plane's TLS files: the CA and a server certificate for
/// `localhost`.
fn control_plane(dir: &Dir, ca: &CertificateAuthority) -> TlsFiles {
    let server = ca
        .issue_server_certificate(
            &["localhost".to_owned(), "127.0.0.1".to_owned()],
            CertificatePolicy::default().validity(present()),
        )
        .unwrap();
    TlsFiles {
        ca_file: dir.write("ca.pem", ca.certificate_pem()),
        cert_file: dir.write("server.pem", &server.certificate_pem),
        key_file: dir.write("server.key", &server.key_pem),
    }
}

/// A node's TLS files: the CA it pins and the certificate `issuer` issued for
/// its CSR. Returns the files and the certificate's fingerprint.
fn node(
    dir: &Dir,
    pinned: &CertificateAuthority,
    issuer: &CertificateAuthority,
) -> (TlsFiles, String) {
    let csr = node_csr(&name("edge-1")).unwrap();
    let certificate = issuer
        .issue_node_certificate(
            NodeId::generate(),
            &name("edge-1"),
            &csr.csr_pem,
            CertificatePolicy::default().validity(present()),
        )
        .unwrap();
    let files = TlsFiles {
        ca_file: dir.write("node-ca.pem", pinned.certificate_pem()),
        cert_file: dir.write("node.pem", &certificate.pem),
        key_file: dir.write("node.key", &csr.key_pem),
    };
    (files, certificate.fingerprint)
}

/// Runs a TLS handshake in memory; returns both finished connections.
fn connect(
    client: Arc<ClientConfig>,
    server: Arc<ServerConfig>,
    host: &str,
) -> Result<(ClientConnection, ServerConnection), String> {
    let mut client =
        ClientConnection::new(client, ServerName::try_from(host.to_owned()).unwrap()).unwrap();
    let mut server = ServerConnection::new(server).unwrap();
    for _ in 0..16 {
        let mut bytes = Vec::new();
        while client.wants_write() {
            client.write_tls(&mut bytes).unwrap();
        }
        let mut input = bytes.as_slice();
        while !input.is_empty() {
            server.read_tls(&mut input).unwrap();
            server
                .process_new_packets()
                .map_err(|e| format!("server: {e}"))?;
        }
        let mut bytes = Vec::new();
        while server.wants_write() {
            server.write_tls(&mut bytes).unwrap();
        }
        let mut input = bytes.as_slice();
        while !input.is_empty() {
            client.read_tls(&mut input).unwrap();
            client
                .process_new_packets()
                .map_err(|e| format!("client: {e}"))?;
        }
        if !client.is_handshaking() && !server.is_handshaking() {
            return Ok((client, server));
        }
    }
    Err("the handshake did not finish".to_owned())
}

/// Runs a TLS handshake in memory; returns the fingerprint of the client
/// certificate the server saw.
fn handshake(
    client: Arc<ClientConfig>,
    server: Arc<ServerConfig>,
    host: &str,
) -> Result<Option<String>, String> {
    let (_, server) = connect(client, server, host)?;
    Ok(server
        .peer_certificates()
        .and_then(|chain| chain.first())
        .map(tls::fingerprint))
}

#[test]
fn issued_certificates_authenticate_both_ends_of_the_grpc_link() {
    let dir = Dir::new();
    let ca = CertificateAuthority::generate(present()).unwrap();
    let cp = control_plane(&dir, &ca);
    let (node_files, fingerprint) = node(&dir, &ca, &ca);

    let seen = handshake(
        node_files.client_config().unwrap(),
        cp.server_config().unwrap(),
        "localhost",
    )
    .unwrap();
    assert_eq!(seen, Some(fingerprint), "the server identifies the node");
}

#[test]
fn a_node_certificate_from_another_ca_is_refused() {
    let dir = Dir::new();
    let ca = CertificateAuthority::generate(present()).unwrap();
    let foreign = CertificateAuthority::generate(present()).unwrap();
    let cp = control_plane(&dir, &ca);
    let (node_files, _) = node(&dir, &ca, &foreign);
    let err = handshake(
        node_files.client_config().unwrap(),
        cp.server_config().unwrap(),
        "localhost",
    )
    .unwrap_err();
    assert!(err.starts_with("server:"), "{err}");
}

#[test]
fn an_agent_pinning_another_ca_refuses_the_control_plane() {
    let dir = Dir::new();
    let ca = CertificateAuthority::generate(present()).unwrap();
    let foreign = CertificateAuthority::generate(present()).unwrap();
    let cp = control_plane(&dir, &ca);
    let (node_files, _) = node(&dir, &foreign, &ca);
    let err = handshake(
        node_files.client_config().unwrap(),
        cp.server_config().unwrap(),
        "localhost",
    )
    .unwrap_err();
    assert!(err.starts_with("client:"), "{err}");
}

#[test]
fn the_grpc_link_negotiates_the_hybrid_post_quantum_key_exchange() {
    let dir = Dir::new();
    let ca = CertificateAuthority::generate(present()).unwrap();
    let cp = control_plane(&dir, &ca);
    let (node_files, _) = node(&dir, &ca, &ca);

    let (client, server) = connect(
        node_files.client_config().unwrap(),
        cp.server_config().unwrap(),
        "localhost",
    )
    .unwrap();
    for (end, group) in [
        ("agent", client.negotiated_key_exchange_group()),
        ("control plane", server.negotiated_key_exchange_group()),
    ] {
        assert_eq!(
            group.map(SupportedKxGroup::name),
            Some(NamedGroup::X25519MLKEM768),
            "the {end} uses X25519 + ML-KEM-768",
        );
    }
    assert_eq!(client.protocol_version(), Some(ProtocolVersion::TLSv1_3));
}

#[test]
fn an_agent_falls_back_to_x25519_with_a_classical_peer() {
    let dir = Dir::new();
    let ca = CertificateAuthority::generate(present()).unwrap();
    let cp = control_plane(&dir, &ca);
    let (node_files, _) = node(&dir, &ca, &ca);

    // A peer without ML-KEM support (for example an older TLS stack).
    let mut classical = aws_lc_rs::default_provider();
    classical.kx_groups = vec![aws_lc_rs::kx_group::X25519];
    let server = ServerConfig::builder_with_provider(Arc::new(classical))
        .with_protocol_versions(&[&TLS13])
        .unwrap()
        .with_no_client_auth()
        .with_cert_resolver(Arc::new(SingleCertAndKey::from(
            cp.certified_key().unwrap(),
        )));

    let (client, _) = connect(
        node_files.client_config().unwrap(),
        Arc::new(server),
        "localhost",
    )
    .unwrap();
    assert_eq!(
        client
            .negotiated_key_exchange_group()
            .map(SupportedKxGroup::name),
        Some(NamedGroup::X25519),
    );
}
