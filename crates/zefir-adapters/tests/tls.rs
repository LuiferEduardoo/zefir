//! Tests for the mutual TLS material of the gRPC link: PEM loading, key file
//! permissions, fingerprints and the rustls configurations. Certificates are
//! generated in-test with rcgen; no private key is committed.
#![cfg(feature = "tls")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};

use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair};
use sha2::{Digest as _, Sha256};
use zefir_adapters::tls::{
    self, TlsError, TlsFiles, certificate_identity, fingerprint, read_certificates,
    read_private_key,
};
use zefir_domain::Timestamp;

struct Pki {
    dir: tempfile::TempDir,
}

impl Pki {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn write(&self, name: &str, contents: &str, mode: u32) -> PathBuf {
        let path = self.dir.path().join(name);
        std::fs::write(&path, contents).unwrap();
        set_mode(&path, mode);
        path
    }

    /// A CA and a leaf it signed, written as `ca.pem`, `leaf.pem` and
    /// `leaf.key` (mode 0600). Returns the files and the leaf's DER bytes.
    fn issue(&self, not_after: (i32, u8, u8)) -> (TlsFiles, Vec<u8>) {
        let ca_key = KeyPair::generate().unwrap();
        let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
        ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        let ca = ca_params.self_signed(&ca_key).unwrap();
        let issuer = Issuer::new(ca_params, ca_key);

        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
        params.not_after = rcgen::date_time_ymd(not_after.0, not_after.1, not_after.2);
        let leaf = params.signed_by(&key, &issuer).unwrap();
        let files = TlsFiles {
            ca_file: self.write("ca.pem", &ca.pem(), 0o644),
            cert_file: self.write("leaf.pem", &leaf.pem(), 0o644),
            key_file: self.write("leaf.key", &key.serialize_pem(), 0o600),
        };
        (files, leaf.der().to_vec())
    }
}

#[cfg(unix)]
fn set_mode(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[cfg(not(unix))]
fn set_mode(_path: &Path, _mode: u32) {}

#[test]
fn fingerprints_are_the_lowercase_sha256_of_the_der_certificate() {
    let pki = Pki::new();
    let (files, der) = pki.issue((2040, 1, 2));
    let expected = hex::encode(Sha256::digest(&der));
    let chain = read_certificates(&files.cert_file).unwrap();
    assert_eq!(fingerprint(&chain[0]), expected);
    assert_eq!(expected.len(), 64);
    assert_eq!(expected, expected.to_lowercase());

    let (fp, not_after) = certificate_identity(&files.cert_file).unwrap();
    assert_eq!(fp, expected);
    // 2040-01-02T00:00:00Z
    assert_eq!(not_after, Timestamp::from_millis(2_209_075_200_000));
    assert_eq!(files.leaf().unwrap(), (fp, not_after));
}

#[test]
fn both_ends_build_from_matching_files() {
    let pki = Pki::new();
    let (files, _) = pki.issue((2040, 1, 1));
    let server = files.server_config().unwrap();
    assert_eq!(server.alpn_protocols, vec![b"h2".to_vec()]);
    let client = files.client_config().unwrap();
    assert_eq!(client.alpn_protocols, vec![b"h2".to_vec()]);
}

#[cfg(unix)]
#[test]
fn private_keys_readable_by_others_are_refused() {
    let pki = Pki::new();
    let (files, _) = pki.issue((2040, 1, 1));
    for mode in [0o640, 0o604, 0o644] {
        set_mode(&files.key_file, mode);
        let err = read_private_key(&files.key_file).unwrap_err();
        assert!(
            matches!(err, TlsError::InsecurePermissions { mode: m, .. } if m == mode),
            "{err}"
        );
        assert!(err.to_string().contains("chmod 600"), "{err}");
        assert!(files.client_config().is_err());
    }
    set_mode(&files.key_file, 0o400);
    read_private_key(&files.key_file).unwrap();
}

#[test]
fn files_without_the_expected_section_are_refused() {
    let pki = Pki::new();
    let (files, _) = pki.issue((2040, 1, 1));
    let empty = pki.write("empty.pem", "", 0o600);
    assert!(matches!(
        read_certificates(&empty).unwrap_err(),
        TlsError::Pem { .. }
    ));
    assert!(matches!(
        read_private_key(&empty).unwrap_err(),
        TlsError::Pem { .. }
    ));
    // A certificate is not a key, and the reverse.
    let err = read_private_key(&pki.write(
        "cert-as-key.pem",
        &std::fs::read_to_string(&files.cert_file).unwrap(),
        0o600,
    ))
    .unwrap_err();
    assert!(matches!(err, TlsError::Pem { .. }), "{err}");
    let key_pem = std::fs::read_to_string(&files.key_file).unwrap();
    let err = read_certificates(&files.key_file).unwrap_err();
    assert!(matches!(err, TlsError::Pem { .. }), "{err}");
    assert!(
        !err.to_string().contains(key_pem.lines().nth(1).unwrap()),
        "errors never echo key material"
    );
    assert!(matches!(
        read_certificates(&pki.dir.path().join("missing.pem")).unwrap_err(),
        TlsError::Read { .. }
    ));
}

#[test]
fn a_key_that_does_not_match_the_certificate_is_refused() {
    let pki = Pki::new();
    let (files, _) = pki.issue((2040, 1, 1));
    let other = KeyPair::generate().unwrap();
    let files = TlsFiles {
        key_file: pki.write("other.key", &other.serialize_pem(), 0o600),
        ..files
    };
    assert!(matches!(
        files.server_config().unwrap_err(),
        TlsError::Config(_)
    ));
    assert!(matches!(
        files.client_config().unwrap_err(),
        TlsError::Config(_)
    ));
}

#[test]
fn garbage_is_not_a_certificate() {
    let der = tls::rustls::pki_types::CertificateDer::from(vec![1, 2, 3]);
    assert!(matches!(
        tls::not_after(&der).unwrap_err(),
        TlsError::Certificate(_)
    ));
}
