//! The names of stored backups.

use std::fmt;
use std::str::FromStr;

use super::DatabaseAccess;
use crate::{BackupId, ProjectName, ServiceName, Timestamp, ValidationError};

/// The longest object key (the limit of S3 is 1024 bytes).
pub const MAX_KEY_LEN: usize = 512;

/// The path of a stored backup under its destination:
/// `[prefix/]<project>/<service>/<database>/<UTC time>-<backup id>.<extension>.gz`.
///
/// Every component starts with a letter, a digit or `_` and holds only
/// letters, digits, `_`, `-` and `.`, so a key is a safe relative path (no
/// `..`, no hidden file) and needs no escaping in a URL.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BackupKey(String);

/// What the key of a new backup is made of.
#[derive(Debug, Clone, Copy)]
pub struct KeyParts<'a> {
    /// The destination's prefix, if any.
    pub prefix: Option<&'a str>,
    /// The project of the service.
    pub project: &'a ProjectName,
    /// The service.
    pub service: &'a ServiceName,
    /// What is dumped.
    pub access: &'a DatabaseAccess,
    /// When the job was created.
    pub at: Timestamp,
    /// The job.
    pub id: BackupId,
}

/// `true` when `component` may be part of a [`BackupKey`].
fn is_component(component: &str) -> bool {
    component
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
        && component
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
}

/// `true` for a `/`-separated list of [`is_component`]s.
pub(super) fn is_relative_path(path: &str) -> bool {
    path.split('/').all(is_component)
}

impl BackupKey {
    /// Validates and wraps a key.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] unless `value` is a safe relative path of
    /// at most [`MAX_KEY_LEN`] bytes.
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        if value.len() > MAX_KEY_LEN || !is_relative_path(&value) {
            return Err(ValidationError::new(
                "backup key",
                value.chars().take(MAX_KEY_LEN).collect::<String>(),
                "must be a relative path of letters, digits, '_', '-' and '.'",
            ));
        }
        Ok(Self(value))
    }

    /// The key of a new backup.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] when the prefix is not a valid path or the
    /// key would be too long.
    pub fn for_backup(parts: KeyParts<'_>) -> Result<Self, ValidationError> {
        let KeyParts {
            prefix,
            project,
            service,
            access,
            at,
            id,
        } = parts;
        let path = format!(
            "{project}/{service}/{}/{}-{id}.{}.gz",
            access.database_label(),
            utc_stamp(at),
            access.engine.extension()
        );
        Self::new(match prefix {
            Some(prefix) => format!("{prefix}/{path}"),
            None => path,
        })
    }

    /// Returns the key as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for BackupKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for BackupKey {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// `at` as `YYYYMMDDTHHMMSSZ` (UTC), which sorts by time.
#[must_use]
pub fn utc_stamp(at: Timestamp) -> String {
    let seconds = at.as_millis().div_euclid(1_000);
    let (year, month, day) = civil_from_days(seconds.div_euclid(86_400));
    let second_of_day = seconds.rem_euclid(86_400);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        second_of_day / 3_600,
        second_of_day % 3_600 / 60,
        second_of_day % 60
    )
}

/// The proleptic Gregorian date of a day since 1970-01-01 (Howard Hinnant's
/// `civil_from_days`).
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::EnvKey;
    use crate::backup::{DatabaseEngine, DatabaseIdent};

    #[test]
    fn stamps_are_utc_civil_time() {
        for (seconds, stamp) in [
            (0, "19700101T000000Z"),
            (951_782_400, "20000229T000000Z"),
            (1_709_251_199, "20240229T235959Z"),
            (1_798_416_000, "20261228T000000Z"),
            (4_107_542_400, "21000301T000000Z"),
            (-1, "19691231T235959Z"),
        ] {
            assert_eq!(utc_stamp(Timestamp::from_millis(seconds * 1_000)), stamp);
        }
    }

    #[test]
    fn keys_name_the_service_the_database_and_the_time() {
        let project = ProjectName::new("shop").unwrap();
        let service = ServiceName::new("db").unwrap();
        let id = BackupId::generate();
        let access = DatabaseAccess {
            engine: DatabaseEngine::Postgres,
            database: Some(DatabaseIdent::new("app").unwrap()),
            username: DatabaseIdent::new("app").unwrap(),
            password_key: EnvKey::new("POSTGRES_PASSWORD").unwrap(),
        };
        let parts = KeyParts {
            prefix: None,
            project: &project,
            service: &service,
            access: &access,
            at: Timestamp::EPOCH,
            id,
        };
        assert_eq!(
            BackupKey::for_backup(parts).unwrap().as_str(),
            format!("shop/db/app/19700101T000000Z-{id}.pgdump.gz")
        );
        let mongo = DatabaseAccess {
            engine: DatabaseEngine::Mongodb,
            database: None,
            ..access.clone()
        };
        let key = BackupKey::for_backup(KeyParts {
            prefix: Some("zefir/prod"),
            access: &mongo,
            ..parts
        })
        .unwrap();
        assert_eq!(
            key.as_str(),
            format!("zefir/prod/shop/db/all-databases/19700101T000000Z-{id}.archive.gz")
        );
        assert!(
            BackupKey::for_backup(KeyParts {
                prefix: Some("../up"),
                ..parts
            })
            .is_err()
        );
    }

    #[test]
    fn keys_cannot_escape_their_directory() {
        for bad in [
            "",
            "/etc/passwd",
            "a//b",
            "a/",
            "..",
            "a/../b",
            "./a",
            ".hidden",
            "a/.partial",
            "a b",
            "a\\b",
            "a%2e",
            "a\0",
            "-a",
        ] {
            assert!(BackupKey::new(bad).is_err(), "{bad:?}");
        }
        assert!(BackupKey::new("a".repeat(MAX_KEY_LEN + 1)).is_err());
        assert!("a/b.c/_d-e.gz".parse::<BackupKey>().is_ok());
    }
}
