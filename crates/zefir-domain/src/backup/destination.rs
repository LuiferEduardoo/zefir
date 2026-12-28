//! Where backups are stored.

use std::fmt;
use std::str::FromStr;

use super::key::is_relative_path;
use crate::{
    BackupDestinationId, DisplayName, RegistryHost, SealedSecret, SecretValue, Timestamp,
    ValidationError,
};

/// The longest S3 secret access key, in bytes.
pub const MAX_S3_SECRET_LEN: usize = 1_024;

/// The longest prefix, so that a whole key fits in [`super::MAX_KEY_LEN`].
const MAX_PREFIX_LEN: usize = 200;

/// Which destination a policy or a backup uses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DestinationRef {
    /// The disk of the node the database runs on.
    Local,
    /// A configured S3-compatible [`BackupDestination`].
    S3(BackupDestinationId),
}

impl DestinationRef {
    /// The id of an S3 destination.
    #[must_use]
    pub const fn s3_id(self) -> Option<BackupDestinationId> {
        match self {
            Self::Local => None,
            Self::S3(id) => Some(id),
        }
    }
}

impl fmt::Display for DestinationRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local => f.write_str("local"),
            Self::S3(id) => fmt::Display::fmt(id, f),
        }
    }
}

impl FromStr for DestinationRef {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        if s == "local" {
            Ok(Self::Local)
        } else {
            s.parse().map(Self::S3)
        }
    }
}

/// How the bucket appears in the URL of a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum S3Addressing {
    /// `https://endpoint/bucket/key` (every provider).
    #[default]
    Path,
    /// `https://bucket.endpoint/key` (required by some providers).
    VirtualHost,
}

impl S3Addressing {
    /// Stable string form.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Path => "path",
            Self::VirtualHost => "virtual_host",
        }
    }
}

impl FromStr for S3Addressing {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "path" => Ok(Self::Path),
            "virtual_host" => Ok(Self::VirtualHost),
            _ => Err(ValidationError::new(
                "addressing",
                s,
                "expected path or virtual_host",
            )),
        }
    }
}

/// A bucket of an S3-compatible provider, without the secret key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Location {
    /// `https://host[:port]`.
    pub endpoint: String,
    /// The region requests are signed for (`us-east-1`, `auto`, ...).
    pub region: String,
    /// The bucket.
    pub bucket: String,
    /// The folder backups go under, without leading or trailing `/`.
    pub prefix: Option<String>,
    /// The access key id.
    pub access_key_id: String,
    /// How the bucket appears in URLs.
    pub addressing: S3Addressing,
}

impl S3Location {
    /// Checks and normalizes the location: the endpoint loses a trailing `/`,
    /// its host is lowercased, and an empty prefix becomes `None`.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] unless the endpoint is an `https` origin
    /// (no user, path or query), and the bucket, region, prefix and access key
    /// are well formed.
    pub fn normalized(self) -> Result<Self, ValidationError> {
        let endpoint = normalize_endpoint(&self.endpoint)?;
        let bucket = &self.bucket;
        let bucket_ok = (3..=63).contains(&bucket.len())
            && bucket
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'.')
            && bucket.starts_with(|c: char| c.is_ascii_alphanumeric())
            && bucket.ends_with(|c: char| c.is_ascii_alphanumeric())
            && !bucket.contains("..");
        if !bucket_ok {
            return Err(ValidationError::new(
                "bucket",
                bucket.chars().take(80).collect::<String>(),
                "must be 3 to 63 lowercase letters, digits, '-' or '.'",
            ));
        }
        if self.addressing == S3Addressing::VirtualHost && bucket.contains('.') {
            return Err(ValidationError::new(
                "bucket",
                bucket,
                "a name with '.' breaks TLS with virtual_host addressing; use path",
            ));
        }
        let region_ok = (1..=64).contains(&self.region.len())
            && self
                .region
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
        if !region_ok {
            return Err(ValidationError::new(
                "region",
                self.region.chars().take(80).collect::<String>(),
                "must be 1 to 64 letters, digits or '-' (use us-east-1 or auto when the provider has none)",
            ));
        }
        let key_ok = (1..=256).contains(&self.access_key_id.len())
            && self
                .access_key_id
                .bytes()
                .all(|b| b.is_ascii_graphic() && b != b'/');
        if !key_ok {
            return Err(ValidationError::new(
                "access key id",
                self.access_key_id.chars().take(80).collect::<String>(),
                "must be 1 to 256 printable characters without spaces or '/'",
            ));
        }
        let prefix = self
            .prefix
            .as_deref()
            .map(|p| p.trim_matches('/'))
            .filter(|p| !p.is_empty())
            .map(str::to_owned);
        if let Some(prefix) = &prefix
            && (prefix.len() > MAX_PREFIX_LEN || !is_relative_path(prefix))
        {
            return Err(ValidationError::new(
                "prefix",
                prefix.chars().take(MAX_PREFIX_LEN).collect::<String>(),
                "must be a path of letters, digits, '_', '-' and '.', at most 200 characters",
            ));
        }
        Ok(Self {
            endpoint,
            prefix,
            ..self
        })
    }

    /// The associated data that binds the sealed secret key to this
    /// destination: a ciphertext moved to another row, or a row pointed at
    /// another server, bucket or account, fails to open.
    #[must_use]
    pub fn associated_data(&self, id: BackupDestinationId) -> Vec<u8> {
        format!(
            "zefir:backup-destination:v1:{id}:{}:{}:{}",
            self.endpoint, self.bucket, self.access_key_id
        )
        .into_bytes()
    }

    /// `true` when a secret key sealed for `self` still opens for `other`.
    #[must_use]
    pub fn shares_secret_with(&self, other: &Self) -> bool {
        self.endpoint == other.endpoint
            && self.bucket == other.bucket
            && self.access_key_id == other.access_key_id
    }
}

/// `https://host[:port]`, lowercased.
fn normalize_endpoint(raw: &str) -> Result<String, ValidationError> {
    // The input may hold credentials (`https://key:secret@host`): never echo it.
    let err = |reason: &str| Err(ValidationError::new("endpoint", "", reason));
    let raw = raw.trim();
    let Some(authority) = raw.strip_prefix("https://") else {
        return err("must start with https://");
    };
    let authority = authority.strip_suffix('/').unwrap_or(authority);
    if authority.contains(['/', '?', '#', '@', '\\', '%']) {
        return err("must be https://host[:port] without user, path or query");
    }
    match RegistryHost::new(authority) {
        Ok(host) => Ok(format!("https://{host}")),
        Err(_) => err("must be https://host[:port] with a valid host"),
    }
}

/// Checks an S3 secret access key. The error never shows the value.
///
/// # Errors
///
/// Returns a [`ValidationError`] if it is empty, too long, or not printable
/// ASCII without spaces (which usually means a broken copy).
pub fn validate_s3_secret(secret: &SecretValue) -> Result<(), ValidationError> {
    let bytes = secret.expose();
    if bytes.is_empty()
        || bytes.len() > MAX_S3_SECRET_LEN
        || !bytes.iter().all(u8::is_ascii_graphic)
    {
        return Err(ValidationError::new(
            "secret access key",
            "<redacted>",
            "must be 1 to 1024 printable characters without spaces",
        ));
    }
    Ok(())
}

/// A stored S3 destination: the secret access key is sealed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupDestination {
    /// Identifier.
    pub id: BackupDestinationId,
    /// The name shown to users (unique).
    pub name: DisplayName,
    /// The bucket.
    pub location: S3Location,
    /// The sealed secret access key (see [`S3Location::associated_data`]).
    pub sealed: SealedSecret,
    /// Creation time.
    pub created_at: Timestamp,
    /// Last update time.
    pub updated_at: Timestamp,
}

/// Everything a node needs to reach an S3 destination. `Debug` never shows the
/// secret key, whose memory is zeroed on drop; it is never written on the node.
#[derive(Clone, PartialEq, Eq)]
pub struct S3Access {
    /// The destination.
    pub id: BackupDestinationId,
    /// The bucket.
    pub location: S3Location,
    /// The secret access key.
    pub secret_key: SecretValue,
}

impl fmt::Debug for S3Access {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3Access")
            .field("id", &self.id)
            .field("location", &self.location)
            .field("secret_key", &"<redacted>")
            .finish()
    }
}

/// Where a job stores or reads a dump.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageTarget {
    /// The node's own disk.
    Local,
    /// An S3-compatible bucket.
    S3(S3Access),
}

impl StorageTarget {
    /// The destination, without credentials.
    #[must_use]
    pub const fn destination(&self) -> DestinationRef {
        match self {
            Self::Local => DestinationRef::Local,
            Self::S3(access) => DestinationRef::S3(access.id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn location() -> S3Location {
        S3Location {
            endpoint: "https://s3.example.com".into(),
            region: "us-east-1".into(),
            bucket: "backups".into(),
            prefix: None,
            access_key_id: "AKID".into(),
            addressing: S3Addressing::Path,
        }
    }

    #[test]
    fn endpoints_are_https_origins() {
        for (raw, normalized) in [
            ("https://s3.example.com", "https://s3.example.com"),
            ("https://S3.Example.com/", "https://s3.example.com"),
            (" https://minio.lan:9000 ", "https://minio.lan:9000"),
            ("https://10.0.0.1:9000", "https://10.0.0.1:9000"),
            ("https://[::1]:9000", "https://[::1]:9000"),
        ] {
            let result = S3Location {
                endpoint: raw.into(),
                ..location()
            }
            .normalized();
            assert_eq!(result.unwrap().endpoint, normalized);
        }
        for bad in [
            "",
            "s3.example.com",
            "http://s3.example.com",
            "https://",
            "https://key:s3cr3t@s3.example.com",
            "https://s3.example.com/bucket",
            "https://s3.example.com?x=1",
            "https://s3.example.com#x",
            "https://s3.example.com:0x",
            "https://https://s3.example.com",
        ] {
            let err = S3Location {
                endpoint: bad.into(),
                ..location()
            }
            .normalized()
            .unwrap_err()
            .to_string();
            assert!(!err.contains("s3cr3t"), "{err}");
        }
    }

    #[test]
    fn buckets_regions_and_access_keys_are_checked() {
        for bucket in ["ab", "Upper", "-x-", "a..b", "a_b", "a/b"] {
            let bad = S3Location {
                bucket: bucket.into(),
                ..location()
            };
            assert!(bad.normalized().is_err(), "{bucket}");
        }
        let dotted = S3Location {
            bucket: "my.bucket".into(),
            ..location()
        };
        assert!(dotted.clone().normalized().is_ok());
        assert!(
            S3Location {
                addressing: S3Addressing::VirtualHost,
                ..dotted
            }
            .normalized()
            .is_err()
        );
        for region in ["", "us east", "a/b"] {
            let bad = S3Location {
                region: region.into(),
                ..location()
            };
            assert!(bad.normalized().is_err(), "{region:?}");
        }
        for key in ["", "a b", "a/b", "a\n"] {
            let bad = S3Location {
                access_key_id: key.into(),
                ..location()
            };
            assert!(bad.normalized().is_err(), "{key:?}");
        }
    }

    #[test]
    fn prefixes_are_clean_relative_paths() {
        for (raw, normalized) in [
            (Some("/zefir/prod/"), Some("zefir/prod")),
            (Some("/"), None),
            (Some(""), None),
            (None, None),
        ] {
            let result = S3Location {
                prefix: raw.map(str::to_owned),
                ..location()
            }
            .normalized()
            .unwrap();
            assert_eq!(result.prefix.as_deref(), normalized);
        }
        for bad in ["../x", "a//b", "a b"] {
            let result = S3Location {
                prefix: Some(bad.into()),
                ..location()
            };
            assert!(result.normalized().is_err(), "{bad}");
        }
    }

    #[test]
    fn the_secret_is_bound_to_the_server_the_bucket_and_the_account() {
        let id = BackupDestinationId::generate();
        let base = location();
        let aad = base.associated_data(id);
        assert_ne!(aad, base.associated_data(BackupDestinationId::generate()));
        for changed in [
            S3Location {
                endpoint: "https://evil.example.com".into(),
                ..base.clone()
            },
            S3Location {
                bucket: "other".into(),
                ..base.clone()
            },
            S3Location {
                access_key_id: "OTHER".into(),
                ..base.clone()
            },
        ] {
            assert_ne!(changed.associated_data(id), aad);
            assert!(!base.shares_secret_with(&changed));
        }
        let moved = S3Location {
            prefix: Some("x".into()),
            region: "auto".into(),
            ..base.clone()
        };
        assert_eq!(moved.associated_data(id), aad);
        assert!(base.shares_secret_with(&moved));
    }

    #[test]
    fn secrets_are_validated_and_never_printed() {
        assert!(validate_s3_secret(&SecretValue::new("abc/+=")).is_ok());
        for bad in ["", "a b", "a\n"] {
            assert!(validate_s3_secret(&SecretValue::new(bad)).is_err());
        }
        let err = validate_s3_secret(&SecretValue::new("hunter 2")).unwrap_err();
        assert!(!err.to_string().contains("hunter"));
        let target = StorageTarget::S3(S3Access {
            id: BackupDestinationId::generate(),
            location: location(),
            secret_key: SecretValue::new("hunter2"),
        });
        assert!(!format!("{target:?}").contains("hunter2"));
    }

    #[test]
    fn references_round_trip() {
        let s3 = DestinationRef::S3(BackupDestinationId::generate());
        for reference in [DestinationRef::Local, s3] {
            assert_eq!(
                reference.to_string().parse::<DestinationRef>().unwrap(),
                reference
            );
        }
        assert!("remote".parse::<DestinationRef>().is_err());
        assert_eq!(DestinationRef::Local.s3_id(), None);
        assert!(s3.s3_id().is_some());
        for addressing in [S3Addressing::Path, S3Addressing::VirtualHost] {
            assert_eq!(
                addressing.as_str().parse::<S3Addressing>().unwrap(),
                addressing
            );
        }
    }
}
