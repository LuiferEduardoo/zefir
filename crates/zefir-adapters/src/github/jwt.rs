//! The JSON Web Token a GitHub App authenticates with: RS256 (RSA PKCS#1
//! v1.5 with SHA-256) over `{"iat","exp","iss"}`, signed with the App's
//! private key through `aws-lc-rs` (no JWT crate).

use std::fmt;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{RSA_PKCS1_SHA256, RsaKeyPair};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use rustls_pki_types::PrivateKeyDer;
use rustls_pki_types::pem::PemObject as _;
use zefir_domain::Timestamp;
use zefir_domain::ports::GithubError;

/// Seconds the `iat` claim is set in the past, for clock drift (GitHub's
/// recommendation).
const BACKDATE_SECS: i64 = 60;

/// Lifetime of a token in seconds (GitHub allows at most 10 minutes).
const LIFETIME_SECS: i64 = 540;

/// A GitHub App's signing key.
pub struct AppKey {
    key: RsaKeyPair,
}

impl fmt::Debug for AppKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppKey").finish_non_exhaustive()
    }
}

impl AppKey {
    /// Parses the PEM private key GitHub hands out (`RSA PRIVATE KEY`,
    /// PKCS#1) or a PKCS#8 `PRIVATE KEY`.
    ///
    /// # Errors
    ///
    /// [`GithubError::InvalidKey`] when it is not an RSA private key. The
    /// message never contains key material.
    pub fn from_pem(pem: &[u8]) -> Result<Self, GithubError> {
        let der = PrivateKeyDer::from_pem_slice(pem)
            .map_err(|_| GithubError::InvalidKey("not a PEM private key".to_owned()))?;
        let key = match &der {
            PrivateKeyDer::Pkcs1(der) => RsaKeyPair::from_der(der.secret_pkcs1_der()),
            PrivateKeyDer::Pkcs8(der) => RsaKeyPair::from_pkcs8(der.secret_pkcs8_der()),
            _ => {
                return Err(GithubError::InvalidKey("not an RSA private key".to_owned()));
            }
        }
        .map_err(|_| GithubError::InvalidKey("the RSA key is rejected".to_owned()))?;
        Ok(Self { key })
    }

    /// A token for app `app_id` valid from `now - 60 s` to `now + 9 min`.
    ///
    /// # Errors
    ///
    /// [`GithubError::InvalidKey`] if signing fails.
    pub fn jwt(&self, app_id: u64, now: Timestamp) -> Result<String, GithubError> {
        let now = now.as_millis() / 1_000;
        let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
        let claims = URL_SAFE_NO_PAD.encode(format!(
            r#"{{"iat":{},"exp":{},"iss":"{app_id}"}}"#,
            now - BACKDATE_SECS,
            now + LIFETIME_SECS
        ));
        let message = format!("{header}.{claims}");
        let mut signature = vec![0; self.key.public_modulus_len()];
        self.key
            .sign(
                &RSA_PKCS1_SHA256,
                &SystemRandom::new(),
                message.as_bytes(),
                &mut signature,
            )
            .map_err(|_| GithubError::InvalidKey("signing failed".to_owned()))?;
        Ok(format!("{message}.{}", URL_SAFE_NO_PAD.encode(signature)))
    }
}

#[cfg(test)]
mod tests {
    use aws_lc_rs::signature::{RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};

    use super::*;

    /// A throwaway 2048-bit RSA key, generated once per test run: no
    /// private key is ever committed (the repository ignores `*.pem`).
    static KEY_PKCS8_DER: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(|| {
        use aws_lc_rs::encoding::AsDer as _;
        let key = aws_lc_rs::rsa::KeyPair::generate(aws_lc_rs::rsa::KeySize::Rsa2048).unwrap();
        let der: aws_lc_rs::encoding::Pkcs8V1Der<'static> = key.as_der().unwrap();
        der.as_ref().to_vec()
    });

    /// PEM-encodes `der` under `label`, 64 base64 characters per line.
    fn pem(label: &str, der: &[u8]) -> String {
        let body = base64::engine::general_purpose::STANDARD.encode(der);
        let lines: Vec<&str> = body
            .as_bytes()
            .chunks(64)
            .map(|c| std::str::from_utf8(c).unwrap())
            .collect();
        format!(
            "-----BEGIN {label}-----\n{}\n-----END {label}-----\n",
            lines.join("\n")
        )
    }

    /// Reads one DER TLV at `at`: (tag, content start, content end).
    fn tlv(der: &[u8], at: usize) -> (u8, usize, usize) {
        let tag = der[at];
        let first = der[at + 1];
        if first < 0x80 {
            return (tag, at + 2, at + 2 + usize::from(first));
        }
        let n = usize::from(first & 0x7f);
        let len = der[at + 2..at + 2 + n]
            .iter()
            .fold(0usize, |acc, b| (acc << 8) | usize::from(*b));
        (tag, at + 2 + n, at + 2 + n + len)
    }

    /// The PKCS#1 `RSAPrivateKey` inside a PKCS#8 `PrivateKeyInfo`
    /// (`SEQUENCE { version, algorithm, OCTET STRING { RSAPrivateKey } }`),
    /// the format GitHub hands out.
    fn pkcs1(pkcs8: &[u8]) -> Vec<u8> {
        let (_, body, _) = tlv(pkcs8, 0);
        let (_, _, version_end) = tlv(pkcs8, body);
        let (_, _, algorithm_end) = tlv(pkcs8, version_end);
        let (tag, start, end) = tlv(pkcs8, algorithm_end);
        assert_eq!(tag, 0x04, "the private key is an OCTET STRING");
        pkcs8[start..end].to_vec()
    }

    fn key_pkcs1_pem() -> String {
        pem("RSA PRIVATE KEY", &pkcs1(&KEY_PKCS8_DER))
    }

    fn key_pkcs8_pem() -> String {
        pem("PRIVATE KEY", &KEY_PKCS8_DER)
    }

    fn verify(key: &AppKey, jwt: &str) {
        let (message, signature) = jwt.rsplit_once('.').unwrap();
        UnparsedPublicKey::new(
            &RSA_PKCS1_2048_8192_SHA256,
            aws_lc_rs::signature::KeyPair::public_key(&key.key)
                .as_ref()
                .to_vec(),
        )
        .verify(
            message.as_bytes(),
            &URL_SAFE_NO_PAD.decode(signature).unwrap(),
        )
        .unwrap();
    }

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn signs_the_token_github_expects() {
        // GitHub hands out PKCS#1 keys.
        let key = AppKey::from_pem(key_pkcs1_pem().as_bytes()).unwrap();
        let jwt = key.jwt(12345, Timestamp::from_millis(NOW * 1_000)).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(
            URL_SAFE_NO_PAD.decode(parts[0]).unwrap(),
            br#"{"alg":"RS256","typ":"JWT"}"#
        );
        assert_eq!(
            String::from_utf8(URL_SAFE_NO_PAD.decode(parts[1]).unwrap()).unwrap(),
            r#"{"iat":1799999940,"exp":1800000540,"iss":"12345"}"#
        );
        verify(&key, &jwt);
        // RS256 (PKCS#1 v1.5) signatures are deterministic.
        assert_eq!(
            jwt,
            key.jwt(12345, Timestamp::from_millis(NOW * 1_000)).unwrap()
        );
    }

    #[test]
    fn the_signature_verifies_with_the_public_key() {
        let key = AppKey::from_pem(key_pkcs8_pem().as_bytes()).unwrap();
        let jwt = key.jwt(7, Timestamp::from_millis(NOW * 1_000)).unwrap();
        verify(&key, &jwt);
    }

    #[test]
    fn refuses_what_is_not_an_rsa_key() {
        for bad in [
            "",
            "not a key",
            "-----BEGIN CERTIFICATE-----\nAAAA\n-----END CERTIFICATE-----",
        ] {
            let err = AppKey::from_pem(bad.as_bytes()).unwrap_err();
            assert!(matches!(err, GithubError::InvalidKey(_)), "{bad:?}");
        }
    }
}
