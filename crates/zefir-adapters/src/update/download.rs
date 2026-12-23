//! Release assets, verified against the release's `SHA256SUMS`.

use std::collections::BTreeMap;
use std::time::Duration;

use sha2::{Digest, Sha256};
use thiserror::Error;
use zefir_domain::update::Version;

/// Where releases are downloaded from (`<base>/v<version>/<asset>`), as in
/// `deploy/install.sh`.
pub const RELEASE_BASE_URL: &str = "https://github.com/LuiferEduardoo/zefir/releases/download";

/// The binaries a release ships, in the order they are installed.
pub const BINARIES: [&str; 3] = ["zefir", "zefir-control", "zefir-agent"];

/// The largest asset downloaded.
pub const MAX_ASSET_BYTES: usize = 256 * 1024 * 1024;

/// The largest `SHA256SUMS` read.
const MAX_SUMS_BYTES: usize = 64 * 1024;

/// A download failed or did not verify.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum DownloadError {
    /// The release URL is not allowed (only `https://`, `file://`, or
    /// `http://` on the loopback interface for tests).
    #[error("refusing the release URL {0}: only https:// (or file://) URLs")]
    Url(String),
    /// The asset could not be downloaded.
    #[error("cannot download {url}: {message}")]
    Fetch {
        /// What was asked for.
        url: String,
        /// Why it failed.
        message: String,
    },
    /// The asset is larger than allowed.
    #[error("{0} is larger than allowed")]
    TooLarge(String),
    /// `SHA256SUMS` is malformed.
    #[error("SHA256SUMS is malformed: {0}")]
    InvalidSums(String),
    /// `SHA256SUMS` has no checksum for the asset.
    #[error("SHA256SUMS has no checksum for {0}")]
    MissingChecksum(String),
    /// The asset does not match its checksum.
    #[error("checksum mismatch for {name}: expected {expected}, got {actual}")]
    Mismatch {
        /// The asset.
        name: String,
        /// From `SHA256SUMS`.
        expected: String,
        /// Of the downloaded bytes.
        actual: String,
    },
    /// This host's architecture has no release asset.
    #[error("unsupported architecture {0} (supported: x86_64, aarch64)")]
    UnsupportedArch(String),
}

/// The release target of this host (`x86_64-unknown-linux-musl` or
/// `aarch64-unknown-linux-musl`), as `install.sh` chooses it.
///
/// # Errors
///
/// Any other architecture.
pub fn host_target() -> Result<&'static str, DownloadError> {
    match std::env::consts::ARCH {
        "x86_64" => Ok("x86_64-unknown-linux-musl"),
        "aarch64" => Ok("aarch64-unknown-linux-musl"),
        other => Err(DownloadError::UnsupportedArch(other.to_owned())),
    }
}

/// The asset name of `binary` (`zefir-agent-0.3.0-x86_64-unknown-linux-musl`).
#[must_use]
pub fn asset_name(binary: &str, version: &Version, target: &str) -> String {
    format!("{binary}-{version}-{target}")
}

/// The checksums of a release, from its `SHA256SUMS` (`sha256sum` format:
/// `<64 hex>  <name>` or `<64 hex> *<name>`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Checksums(BTreeMap<String, String>);

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut out, b| {
        let _ = write!(out, "{b:02x}");
        out
    })
}

impl Checksums {
    /// Parses `SHA256SUMS`. Blank lines are ignored.
    ///
    /// # Errors
    ///
    /// A line that is not a checksum and a name, or a name listed twice with
    /// different checksums.
    pub fn parse(text: &str) -> Result<Self, DownloadError> {
        let mut sums = BTreeMap::new();
        for line in text.lines().filter(|l| !l.trim().is_empty()) {
            let (sum, name) = line
                .split_once(' ')
                .ok_or_else(|| DownloadError::InvalidSums(line.chars().take(80).collect()))?;
            let name = name.trim_start_matches(' ').trim_start_matches('*');
            let sum = sum.to_ascii_lowercase();
            if sum.len() != 64 || !sum.bytes().all(|b| b.is_ascii_hexdigit()) || name.is_empty() {
                return Err(DownloadError::InvalidSums(line.chars().take(80).collect()));
            }
            if let Some(previous) = sums.insert(name.to_owned(), sum.clone())
                && previous != sum
            {
                return Err(DownloadError::InvalidSums(format!(
                    "{name} is listed twice"
                )));
            }
        }
        Ok(Self(sums))
    }

    /// The expected checksum of `name`, lowercase hex.
    #[must_use]
    pub fn expected(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    /// Checks `bytes` against the checksum of `name`.
    ///
    /// # Errors
    ///
    /// No checksum for `name`, or a mismatch.
    pub fn verify(&self, name: &str, bytes: &[u8]) -> Result<(), DownloadError> {
        let expected = self
            .expected(name)
            .ok_or_else(|| DownloadError::MissingChecksum(name.to_owned()))?;
        let actual = hex(&Sha256::digest(bytes));
        if actual != expected {
            return Err(DownloadError::Mismatch {
                name: name.to_owned(),
                expected: expected.to_owned(),
                actual,
            });
        }
        Ok(())
    }
}

/// Whether `url` may be fetched: `https://`, `file://`, or `http://` to the
/// loopback interface (tests and local mirrors).
fn allowed(url: &str) -> bool {
    url.starts_with("https://") || url.starts_with("file://") || is_loopback_http(url)
}

/// Whether `url` is plain HTTP to the loopback interface.
pub(super) fn is_loopback_http(url: &str) -> bool {
    [
        "http://127.0.0.1:",
        "http://127.0.0.1/",
        "http://localhost:",
        "http://localhost/",
    ]
    .iter()
    .any(|prefix| url.starts_with(prefix))
}

/// Downloads release assets from `<base>/v<version>/`. Redirects are only
/// followed to `https://` URLs (GitHub serves assets from its CDN).
#[derive(Debug, Clone)]
pub struct ReleaseDownloader {
    client: reqwest::Client,
    base: String,
}

impl ReleaseDownloader {
    /// A downloader of the releases under `base` (normally
    /// [`RELEASE_BASE_URL`]).
    ///
    /// # Errors
    ///
    /// A `base` that [`allowed`] refuses, or an HTTP client that cannot be
    /// built.
    pub fn new(base: &str, timeout: Duration) -> Result<Self, DownloadError> {
        if !allowed(base) {
            return Err(DownloadError::Url(base.to_owned()));
        }
        let policy = reqwest::redirect::Policy::custom(|attempt| {
            if attempt.previous().len() >= 10 {
                attempt.error("too many redirects")
            } else if attempt.url().scheme() == "https" {
                attempt.follow()
            } else {
                attempt.error("refusing a redirect to a non-https URL")
            }
        });
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .redirect(policy)
            .user_agent(concat!("zefir-updater/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| DownloadError::Fetch {
                url: base.to_owned(),
                message: e.to_string(),
            })?;
        Ok(Self {
            client,
            base: base.trim_end_matches('/').to_owned(),
        })
    }

    fn url(&self, version: &Version, asset: &str) -> String {
        format!("{}/v{version}/{asset}", self.base)
    }

    /// Downloads `url`, at most `limit` bytes.
    async fn fetch(&self, url: &str, limit: usize) -> Result<Vec<u8>, DownloadError> {
        let failed = |message: String| DownloadError::Fetch {
            url: url.to_owned(),
            message,
        };
        if let Some(path) = url.strip_prefix("file://") {
            let bytes = tokio::fs::read(path)
                .await
                .map_err(|e| failed(e.to_string()))?;
            if bytes.len() > limit {
                return Err(DownloadError::TooLarge(url.to_owned()));
            }
            return Ok(bytes);
        }
        let mut response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|e| failed(e.without_url().to_string()))?;
        if !response.status().is_success() {
            return Err(failed(format!("the server answered {}", response.status())));
        }
        if response
            .content_length()
            .is_some_and(|length| length > limit as u64)
        {
            return Err(DownloadError::TooLarge(url.to_owned()));
        }
        let mut body = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| failed(e.without_url().to_string()))?
        {
            if body.len() + chunk.len() > limit {
                return Err(DownloadError::TooLarge(url.to_owned()));
            }
            body.extend_from_slice(&chunk);
        }
        Ok(body)
    }

    /// The release's `SHA256SUMS`.
    ///
    /// # Errors
    ///
    /// A failed download or a malformed file.
    pub async fn checksums(&self, version: &Version) -> Result<Checksums, DownloadError> {
        let bytes = self
            .fetch(&self.url(version, "SHA256SUMS"), MAX_SUMS_BYTES)
            .await?;
        let text = String::from_utf8(bytes)
            .map_err(|_| DownloadError::InvalidSums("not UTF-8".to_owned()))?;
        Checksums::parse(&text)
    }

    /// Downloads `binary` for `target` and verifies it against `sums`.
    ///
    /// # Errors
    ///
    /// A failed download, a missing checksum or a mismatch.
    pub async fn binary(
        &self,
        sums: &Checksums,
        binary: &str,
        version: &Version,
        target: &str,
    ) -> Result<Vec<u8>, DownloadError> {
        let asset = asset_name(binary, version, target);
        // Fail before downloading 50 MB when the release does not list it.
        if sums.expected(&asset).is_none() {
            return Err(DownloadError::MissingChecksum(asset));
        }
        let bytes = self
            .fetch(&self.url(version, &asset), MAX_ASSET_BYTES)
            .await?;
        sums.verify(&asset, &bytes)?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use super::*;

    const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

    #[test]
    fn parses_sha256sum_output() {
        let sums = Checksums::parse(&format!(
            "{EMPTY}  zefir-0.3.0-x86_64-unknown-linux-musl\n\n{}  *install.sh\n",
            EMPTY.to_ascii_uppercase()
        ))
        .unwrap();
        assert_eq!(
            sums.expected("zefir-0.3.0-x86_64-unknown-linux-musl"),
            Some(EMPTY)
        );
        assert_eq!(sums.expected("install.sh"), Some(EMPTY));
        assert_eq!(sums.expected("other"), None);
    }

    #[test]
    fn refuses_malformed_sums() {
        for bad in [
            "nothing",
            "abc  file",
            EMPTY,
            &format!("{}  file", "g".repeat(64)),
            &format!("{EMPTY}  a\n{}  a", "0".repeat(64)),
        ] {
            assert!(Checksums::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn verifies_and_refuses_mismatches() {
        let sums = Checksums::parse(&format!("{EMPTY}  empty\n")).unwrap();
        sums.verify("empty", b"").unwrap();
        assert!(matches!(
            sums.verify("empty", b"tampered"),
            Err(DownloadError::Mismatch { .. })
        ));
        assert_eq!(
            sums.verify("missing", b""),
            Err(DownloadError::MissingChecksum("missing".into()))
        );
    }

    #[test]
    fn only_https_file_and_loopback_http_are_allowed() {
        for ok in [
            RELEASE_BASE_URL,
            "file:///srv/mirror",
            "http://127.0.0.1:8080/releases",
            "http://localhost/releases",
        ] {
            assert!(allowed(ok), "{ok}");
        }
        for bad in [
            "http://github.com/x",
            "http://127.0.0.1.evil.com/x",
            "ftp://example.com",
            "/srv/mirror",
        ] {
            assert!(!allowed(bad), "{bad}");
        }
        assert!(ReleaseDownloader::new("http://example.com", Duration::from_secs(1)).is_err());
    }

    #[test]
    fn names_assets_like_the_release_workflow() {
        let version = Version::parse_release("0.3.0").unwrap();
        assert_eq!(
            asset_name("zefir-agent", &version, "aarch64-unknown-linux-musl"),
            "zefir-agent-0.3.0-aarch64-unknown-linux-musl"
        );
        assert!(host_target().unwrap().ends_with("-unknown-linux-musl"));
    }
}
