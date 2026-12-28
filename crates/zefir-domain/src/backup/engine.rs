//! The supported database engines and how to reach a database inside a service.

use std::fmt;
use std::str::FromStr;

use crate::{EnvKey, ImageRef, Service, ValidationError};

/// A database engine Zefir can dump and restore.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DatabaseEngine {
    /// `PostgreSQL` (`pg_dump`, `pg_restore`, `psql`).
    Postgres,
    /// `MySQL` (`mysqldump`, `mysql`).
    Mysql,
    /// `MariaDB` (`mariadb-dump`, `mariadb`, or their `mysql*` names).
    Mariadb,
    /// `MongoDB` (`mongodump`, `mongorestore`).
    Mongodb,
}

impl DatabaseEngine {
    /// Every engine.
    pub const ALL: [Self; 4] = [Self::Postgres, Self::Mysql, Self::Mariadb, Self::Mongodb];

    /// Stable string form, used for persistence and the API.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Mysql => "mysql",
            Self::Mariadb => "mariadb",
            Self::Mongodb => "mongodb",
        }
    }

    /// The name people know the engine by.
    #[must_use]
    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Postgres => "PostgreSQL",
            Self::Mysql => "MySQL",
            Self::Mariadb => "MariaDB",
            Self::Mongodb => "MongoDB",
        }
    }

    /// The extension of a stored dump, before `.gz`.
    #[must_use]
    pub const fn extension(self) -> &'static str {
        match self {
            Self::Postgres => "pgdump",
            Self::Mysql | Self::Mariadb => "sql",
            Self::Mongodb => "archive",
        }
    }

    /// `true` when a policy must name one database.
    #[must_use]
    pub const fn requires_database(self) -> bool {
        !matches!(self, Self::Mongodb)
    }

    /// The engine an image is known to run, by the last component of its
    /// repository.
    #[must_use]
    pub fn of_image(image: &ImageRef) -> Option<Self> {
        let repository = image.repository();
        match repository.rsplit('/').next()? {
            "postgres" | "postgresql" | "pgvector" | "postgis" => Some(Self::Postgres),
            "mysql" | "mysql-server" => Some(Self::Mysql),
            "mariadb" => Some(Self::Mariadb),
            "mongo" | "mongodb" => Some(Self::Mongodb),
            _ => None,
        }
    }

    /// The administrator the official images create when no variable names one.
    const fn default_username(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Mysql | Self::Mariadb | Self::Mongodb => "root",
        }
    }

    /// The variables holding the administrator's name.
    const fn username_keys(self) -> &'static [&'static str] {
        match self {
            Self::Postgres => &["POSTGRES_USER"],
            // The application user cannot dump routines nor restore definers.
            Self::Mysql | Self::Mariadb => &[],
            Self::Mongodb => &["MONGO_INITDB_ROOT_USERNAME"],
        }
    }

    /// The variables holding the administrator's password, preferred first.
    const fn password_keys(self) -> &'static [&'static str] {
        match self {
            Self::Postgres => &["POSTGRES_PASSWORD"],
            Self::Mysql => &["MYSQL_ROOT_PASSWORD"],
            Self::Mariadb => &["MARIADB_ROOT_PASSWORD", "MYSQL_ROOT_PASSWORD"],
            Self::Mongodb => &["MONGO_INITDB_ROOT_PASSWORD"],
        }
    }

    /// The variables holding the initial database's name.
    const fn database_keys(self) -> &'static [&'static str] {
        match self {
            // The image names the database after the user by default.
            Self::Postgres => &["POSTGRES_DB", "POSTGRES_USER"],
            Self::Mysql => &["MYSQL_DATABASE"],
            Self::Mariadb => &["MARIADB_DATABASE", "MYSQL_DATABASE"],
            // Empty means every database, which is what MongoDB users expect:
            // `MONGO_INITDB_DATABASE` only names where init scripts run.
            Self::Mongodb => &[],
        }
    }
}

impl fmt::Display for DatabaseEngine {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for DatabaseEngine {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::ALL
            .into_iter()
            .find(|engine| engine.as_str() == s)
            .ok_or_else(|| {
                ValidationError::new(
                    "database engine",
                    s,
                    "expected postgres, mysql, mariadb or mongodb",
                )
            })
    }
}

/// The name of a database or of a database user:
/// `[A-Za-z0-9_][A-Za-z0-9_-]{0,62}`.
///
/// Such a name never starts with `-`, so it cannot be read as an option by the
/// dump tools, and holds no quote, so an engine's identifier quotes are enough.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DatabaseIdent(String);

impl DatabaseIdent {
    /// Maximum length (the limit of a `PostgreSQL` identifier).
    pub const MAX_LEN: usize = 63;

    /// Validates and wraps a name.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] if `value` does not follow the pattern.
    pub fn new(value: impl Into<String>) -> Result<Self, ValidationError> {
        let value = value.into();
        let valid = !value.is_empty()
            && value.len() <= Self::MAX_LEN
            && !value.starts_with('-')
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
        if !valid {
            return Err(ValidationError::new(
                "database identifier",
                value.chars().take(80).collect::<String>(),
                "must be 1 to 63 letters, digits, '_' or '-', and not start with '-'",
            ));
        }
        Ok(Self(value))
    }

    /// Returns the name as a string slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for DatabaseIdent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for DatabaseIdent {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::new(s)
    }
}

/// Which database of a service to dump or restore, and as whom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DatabaseAccess {
    /// The engine.
    pub engine: DatabaseEngine,
    /// The database; `None` for every user database (`MongoDB` only).
    pub database: Option<DatabaseIdent>,
    /// The user the tools authenticate as.
    pub username: DatabaseIdent,
    /// The key of the service's secret holding that user's password.
    pub password_key: EnvKey,
}

impl DatabaseAccess {
    /// Checks the access on its own.
    ///
    /// # Errors
    ///
    /// Returns a [`ValidationError`] when the engine needs a database and none
    /// is named, or when the database belongs to the server itself (dropping
    /// it to restore it would break the server).
    pub fn validate(&self) -> Result<(), ValidationError> {
        let Some(database) = &self.database else {
            if self.engine.requires_database() {
                return Err(ValidationError::new(
                    "database",
                    "",
                    format!("is required for {}", self.engine.display_name()),
                ));
            }
            return Ok(());
        };
        let internal: &[&str] = match self.engine {
            DatabaseEngine::Postgres => &["template0", "template1"],
            DatabaseEngine::Mysql | DatabaseEngine::Mariadb => {
                &["mysql", "information_schema", "performance_schema", "sys"]
            }
            DatabaseEngine::Mongodb => &["admin", "config", "local"],
        };
        if internal
            .iter()
            .any(|name| database.as_str().eq_ignore_ascii_case(name))
        {
            return Err(ValidationError::new(
                "database",
                database.as_str(),
                "belongs to the database server itself",
            ));
        }
        Ok(())
    }

    /// Checks the access against the service it is for: the password must be a
    /// secret the service receives.
    ///
    /// # Errors
    ///
    /// See [`Self::validate`]; also when `password_key` is a plain variable or
    /// is not a secret of the service.
    pub fn validate_for(&self, service: &Service) -> Result<(), ValidationError> {
        self.validate()?;
        if service.secrets.iter().any(|s| s.key == self.password_key) {
            return Ok(());
        }
        let reason = if service.env.get(&self.password_key).is_some() {
            "is a plain variable of the service: make it a secret first"
        } else {
            "is not a secret the service receives"
        };
        Err(ValidationError::new(
            "password key",
            self.password_key.as_str(),
            reason,
        ))
    }

    /// The database as shown and used in keys (`all-databases` for all).
    #[must_use]
    pub fn database_label(&self) -> &str {
        self.database
            .as_ref()
            .map_or("all-databases", DatabaseIdent::as_str)
    }
}

/// What a new policy form starts with, guessed from a service. Never applied
/// without the user seeing it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SuggestedAccess {
    /// The engine its image is known to run.
    pub engine: Option<DatabaseEngine>,
    /// The initial database.
    pub database: Option<DatabaseIdent>,
    /// The administrator.
    pub username: Option<DatabaseIdent>,
    /// The secret holding the administrator's password.
    pub password_key: Option<EnvKey>,
}

/// Guesses the access of a service from its image and well-known variables.
#[must_use]
pub fn suggest_access(service: &Service) -> SuggestedAccess {
    let Some(engine) = DatabaseEngine::of_image(&service.image) else {
        return SuggestedAccess::default();
    };
    let variable = |keys: &[&str]| {
        keys.iter().find_map(|key| {
            let key = EnvKey::new(*key).ok()?;
            DatabaseIdent::new(service.env.get(&key)?).ok()
        })
    };
    let username = variable(engine.username_keys())
        .or_else(|| DatabaseIdent::new(engine.default_username()).ok());
    let database = variable(engine.database_keys()).or_else(|| match engine {
        DatabaseEngine::Postgres => username.clone(),
        _ => None,
    });
    SuggestedAccess {
        engine: Some(engine),
        database,
        username,
        password_key: engine
            .password_keys()
            .iter()
            .filter_map(|key| EnvKey::new(*key).ok())
            .find(|key| service.secrets.iter().any(|s| s.key == *key)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ProjectId, SecretRef, ServiceId, ServiceName, Timestamp};

    fn service(image: &str, env: &[(&str, &str)], secrets: &[&str]) -> Service {
        let mut service = Service::new(
            ServiceId::generate(),
            ProjectId::generate(),
            ServiceName::new("db").unwrap(),
            ImageRef::new(image).unwrap(),
            Timestamp::EPOCH,
        );
        for (key, value) in env {
            service.env.insert(EnvKey::new(*key).unwrap(), *value);
        }
        service.secrets = secrets
            .iter()
            .map(|key| SecretRef {
                key: EnvKey::new(*key).unwrap(),
            })
            .collect();
        service
    }

    fn access(engine: DatabaseEngine, database: Option<&str>, key: &str) -> DatabaseAccess {
        DatabaseAccess {
            engine,
            database: database.map(|d| DatabaseIdent::new(d).unwrap()),
            username: DatabaseIdent::new("root").unwrap(),
            password_key: EnvKey::new(key).unwrap(),
        }
    }

    #[test]
    fn engines_round_trip() {
        for engine in DatabaseEngine::ALL {
            assert_eq!(
                engine.to_string().parse::<DatabaseEngine>().unwrap(),
                engine
            );
        }
        assert!("oracle".parse::<DatabaseEngine>().is_err());
    }

    #[test]
    fn identifiers_are_safe_in_argv_and_quotes() {
        let longest = "a".repeat(63);
        for ok in ["app", "_x", "9lives", "my-app_2", longest.as_str()] {
            assert!(DatabaseIdent::new(ok).is_ok(), "{ok}");
        }
        let too_long = "a".repeat(64);
        for bad in [
            "",
            "-x",
            "--help",
            "a b",
            "a\"b",
            "a`b",
            "a'b",
            "a;b",
            "a/b",
            "a.b",
            "$a",
            "ñ",
            "a\n",
            too_long.as_str(),
        ] {
            assert!(DatabaseIdent::new(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn only_mongodb_may_dump_every_database() {
        for engine in DatabaseEngine::ALL {
            let result = access(engine, None, "P").validate();
            assert_eq!(
                result.is_ok(),
                engine == DatabaseEngine::Mongodb,
                "{engine}"
            );
        }
        assert_eq!(
            access(DatabaseEngine::Mongodb, None, "P").database_label(),
            "all-databases"
        );
    }

    #[test]
    fn server_databases_are_refused() {
        for (engine, database) in [
            (DatabaseEngine::Postgres, "template1"),
            (DatabaseEngine::Mysql, "mysql"),
            (DatabaseEngine::Mariadb, "SYS"),
            (DatabaseEngine::Mongodb, "admin"),
        ] {
            assert!(access(engine, Some(database), "P").validate().is_err());
        }
        assert!(
            access(DatabaseEngine::Postgres, Some("postgres"), "P")
                .validate()
                .is_ok()
        );
    }

    #[test]
    fn the_password_must_be_a_secret_of_the_service() {
        let access = access(DatabaseEngine::Postgres, Some("app"), "POSTGRES_PASSWORD");
        let secret = service("postgres:18", &[], &["POSTGRES_PASSWORD"]);
        assert!(access.validate_for(&secret).is_ok());

        let plain = service("postgres:18", &[("POSTGRES_PASSWORD", "hunter2")], &[]);
        let err = access.validate_for(&plain).unwrap_err().to_string();
        assert!(err.contains("make it a secret"), "{err}");
        assert!(!err.contains("hunter2"), "{err}");

        let missing = service("postgres:18", &[], &["OTHER"]);
        let err = access.validate_for(&missing).unwrap_err().to_string();
        assert!(err.contains("not a secret the service receives"), "{err}");
    }

    #[test]
    fn suggestions_follow_the_official_images() {
        let suggested = suggest_access(&service(
            "postgres:18.7-trixie",
            &[("POSTGRES_USER", "app"), ("POSTGRES_DB", "shop")],
            &["POSTGRES_PASSWORD"],
        ));
        assert_eq!(suggested.engine, Some(DatabaseEngine::Postgres));
        assert_eq!(suggested.database.unwrap().as_str(), "shop");
        assert_eq!(suggested.username.unwrap().as_str(), "app");
        assert_eq!(
            suggested.password_key.unwrap().as_str(),
            "POSTGRES_PASSWORD"
        );

        // The user, then `postgres`, name the database when nothing else does.
        let suggested = suggest_access(&service(
            "pgvector/pgvector:1.0.0-pg18",
            &[("POSTGRES_USER", "app")],
            &[],
        ));
        assert_eq!(suggested.database.unwrap().as_str(), "app");
        assert_eq!(suggested.password_key, None);
        let suggested = suggest_access(&service("docker.io/library/postgres", &[], &[]));
        assert_eq!(suggested.database.unwrap().as_str(), "postgres");

        // The application user of MySQL and MariaDB is never suggested.
        let suggested = suggest_access(&service(
            "mysql:9",
            &[("MYSQL_USER", "app"), ("MYSQL_DATABASE", "shop")],
            &["MYSQL_PASSWORD", "MYSQL_ROOT_PASSWORD"],
        ));
        assert_eq!(suggested.engine, Some(DatabaseEngine::Mysql));
        assert_eq!(suggested.username.unwrap().as_str(), "root");
        assert_eq!(
            suggested.password_key.unwrap().as_str(),
            "MYSQL_ROOT_PASSWORD"
        );
        let suggested = suggest_access(&service(
            "mariadb:12",
            &[("MARIADB_DATABASE", "shop")],
            &["MYSQL_ROOT_PASSWORD", "MARIADB_ROOT_PASSWORD"],
        ));
        assert_eq!(suggested.engine, Some(DatabaseEngine::Mariadb));
        assert_eq!(
            suggested.password_key.unwrap().as_str(),
            "MARIADB_ROOT_PASSWORD"
        );

        let suggested = suggest_access(&service(
            "mongo:9",
            &[("MONGO_INITDB_ROOT_USERNAME", "admin")],
            &["MONGO_INITDB_ROOT_PASSWORD"],
        ));
        assert_eq!(suggested.engine, Some(DatabaseEngine::Mongodb));
        assert_eq!(suggested.database, None);
        assert_eq!(suggested.username.unwrap().as_str(), "admin");
    }

    #[test]
    fn unknown_images_suggest_nothing() {
        for image in ["ghcr.io/acme/api:1", "redis:8", "acme/my-postgres:1"] {
            assert_eq!(
                suggest_access(&service(image, &[], &["POSTGRES_PASSWORD"])),
                SuggestedAccess::default(),
                "{image}"
            );
        }
        // A value that is not a valid identifier is not suggested.
        let suggested = suggest_access(&service("mysql:9", &[("MYSQL_DATABASE", "a b")], &[]));
        assert_eq!(suggested.database, None);
    }
}
