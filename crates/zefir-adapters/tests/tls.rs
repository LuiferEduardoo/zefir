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

/// A leaf certificate and its key, PEM, signed by a fresh CA.
fn leaf_pems() -> (String, String) {
    let ca_key = KeyPair::generate().unwrap();
    let mut ca_params = CertificateParams::new(Vec::<String>::new()).unwrap();
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let issuer = Issuer::new(ca_params, ca_key);
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec!["node".to_owned()])
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    (leaf.pem(), key.serialize_pem())
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

/// Writes a file as `install` does (mode 0600), simulating its crash.
fn write_private(path: &Path, contents: impl AsRef<[u8]>) {
    std::fs::write(path, contents).unwrap();
    set_mode(path, 0o600);
}

fn pending(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.new", path.display()))
}

fn node_files(dir: &Path) -> TlsFiles {
    let tls = dir.join("tls");
    TlsFiles {
        ca_file: tls.join("ca.pem"),
        cert_file: tls.join("node.pem"),
        key_file: tls.join("node.key"),
    }
}

#[test]
fn fingerprints_are_parsed_as_operators_type_them() {
    let fp = "ab".repeat(32);
    assert_eq!(tls::parse_fingerprint(&fp).unwrap(), fp);
    assert_eq!(tls::parse_fingerprint(&fp.to_uppercase()).unwrap(), fp);
    let colons = fp
        .as_bytes()
        .chunks(2)
        .map(|pair| std::str::from_utf8(pair).unwrap())
        .collect::<Vec<_>>()
        .join(":");
    assert_eq!(tls::parse_fingerprint(&format!(" {colons} ")).unwrap(), fp);
    for bad in ["", "ab", &"ab".repeat(33), &"zz".repeat(32)] {
        assert!(tls::parse_fingerprint(bad).is_err(), "{bad}");
    }
}

#[test]
fn install_writes_private_files_and_replaces_them_whole() {
    let pki = Pki::new();
    let files = node_files(pki.dir.path());
    let (cert, key) = leaf_pems();
    let (ca, _) = leaf_pems();
    files.install(Some(&ca), &cert, &key).unwrap();
    assert_eq!(read(&files.ca_file), ca);
    assert_eq!(read(&files.cert_file), cert);
    assert_eq!(read(&files.key_file), key);
    #[cfg(unix)]
    {
        assert_eq!(mode(files.ca_file.parent().unwrap()), 0o700);
        for path in [&files.ca_file, &files.cert_file, &files.key_file] {
            assert_eq!(mode(path), 0o600, "{}", path.display());
        }
    }
    read_private_key(&files.key_file).unwrap();

    // A renewal keeps the CA and leaves nothing pending.
    let (cert2, key2) = leaf_pems();
    files.install(None, &cert2, &key2).unwrap();
    assert_eq!(read(&files.ca_file), ca);
    assert_eq!(
        (read(&files.cert_file), read(&files.key_file)),
        (cert2, key2)
    );
    for path in [&files.ca_file, &files.cert_file, &files.key_file] {
        assert!(!pending(path).exists());
    }
    assert!(!files.finish_pending().unwrap());
}

#[test]
fn install_refuses_a_key_that_does_not_match() {
    let pki = Pki::new();
    let files = node_files(pki.dir.path());
    let (cert, _) = leaf_pems();
    let (_, other_key) = leaf_pems();
    let err = files.install(None, &cert, &other_key).unwrap_err();
    assert!(matches!(err, TlsError::Config(_)), "{err}");
    assert!(!err.to_string().contains(other_key.lines().nth(1).unwrap()));
    assert!(!files.key_file.exists() && !pending(&files.key_file).exists());
}

#[test]
fn an_interrupted_install_is_completed_or_discarded() {
    let pki = Pki::new();
    let files = node_files(pki.dir.path());
    let (cert, key) = leaf_pems();
    files.install(None, &cert, &key).unwrap();
    let (new_cert, new_key) = leaf_pems();

    // Crash before any rename: both pending files are complete.
    write_private(&pending(&files.key_file), &new_key);
    write_private(&pending(&files.cert_file), &new_cert);
    assert!(files.finish_pending().unwrap());
    assert_eq!(read(&files.cert_file), new_cert);
    assert_eq!(read(&files.key_file), new_key);

    // Crash between the renames: the key is already in place.
    let (cert3, key3) = leaf_pems();
    write_private(&files.key_file, &key3);
    write_private(&pending(&files.cert_file), &cert3);
    assert!(files.finish_pending().unwrap());
    assert_eq!(read(&files.cert_file), cert3);
    files.certified_key().unwrap();

    // Crash while writing: an incomplete pair is dropped, the files stay.
    let (cert4, key4) = leaf_pems();
    write_private(&pending(&files.key_file), &key4);
    assert!(!files.finish_pending().unwrap());
    write_private(&pending(&files.key_file), &key4);
    write_private(&pending(&files.cert_file), &cert4[..cert4.len() / 2]);
    assert!(!files.finish_pending().unwrap());
    assert!(!pending(&files.key_file).exists() && !pending(&files.cert_file).exists());
    assert_eq!(read(&files.cert_file), cert3);
    files.certified_key().unwrap();
}

#[cfg(feature = "pki")]
mod pinned {
    use tls::rustls::client::danger::ServerCertVerifier as _;
    use tls::rustls::pki_types::{ServerName, UnixTime};
    use zefir_adapters::pki::CertificateAuthority;
    use zefir_adapters::tls::{PinnedCaVerifier, parse_certificates};
    use zefir_domain::Validity;

    use super::*;
    use tls::rustls::pki_types::CertificateDer;

    fn now() -> Timestamp {
        Timestamp::from_millis(
            i64::try_from(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_millis(),
            )
            .unwrap(),
        )
    }

    /// A CA and the server chain (leaf, CA) it issued for `cp.example.com`.
    fn server() -> (
        CertificateAuthority,
        Vec<tls::rustls::pki_types::CertificateDer<'static>>,
    ) {
        let start = now().saturating_sub(std::time::Duration::from_mins(5));
        let ca = CertificateAuthority::generate(start).unwrap();
        let leaf = ca
            .issue_server_certificate(
                &["cp.example.com".to_owned()],
                Validity {
                    not_before: start,
                    not_after: start.saturating_add(std::time::Duration::from_hours(24)),
                },
            )
            .unwrap();
        let mut chain = parse_certificates(&leaf.certificate_pem).unwrap();
        chain.extend(parse_certificates(ca.certificate_pem()).unwrap());
        (ca, chain)
    }

    fn verify(verifier: &PinnedCaVerifier, chain: &[CertificateDer<'_>], host: &str) -> bool {
        verifier
            .verify_server_cert(
                &chain[0],
                &chain[1..],
                &ServerName::try_from(host.to_owned()).unwrap(),
                &[],
                UnixTime::now(),
            )
            .is_ok()
    }

    #[test]
    fn only_a_chain_with_the_pinned_ca_is_accepted() {
        let (ca, chain) = server();
        let verifier = PinnedCaVerifier::new(&ca.fingerprint().to_uppercase()).unwrap();
        assert_eq!(verifier.fingerprint(), ca.fingerprint());
        assert!(verify(&verifier, &chain, "cp.example.com"));
        assert!(!verifier.mismatch_seen());
        // The usual checks still apply.
        assert!(!verify(&verifier, &chain, "other.example.com"));
        assert!(!verifier.mismatch_seen());
        let client = verifier.client_config().unwrap();
        assert_eq!(client.alpn_protocols, vec![b"h2".to_vec()]);

        // Another CA, or a chain without its CA, is refused.
        let (other, _) = server();
        let verifier = PinnedCaVerifier::new(other.fingerprint()).unwrap();
        assert!(!verify(&verifier, &chain, "cp.example.com"));
        assert!(verifier.mismatch_seen());
        let verifier = PinnedCaVerifier::new(ca.fingerprint()).unwrap();
        assert!(!verify(&verifier, &chain[..1], "cp.example.com"));
        assert!(verifier.mismatch_seen());
        assert!(PinnedCaVerifier::new("not a fingerprint").is_err());
    }
}
