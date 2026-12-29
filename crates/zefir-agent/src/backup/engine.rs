//! The commands and the SQL of each engine: pure functions.
//!
//! Every program runs inside the database's own container, so its version
//! always matches the server's. Passwords only travel in the environment of
//! the `docker exec`: `PGPASSWORD` for `PostgreSQL`; for the others the content
//! of an option file, which a constant shell wrapper feeds on descriptor 3 so
//! that standard input stays free for a restore. No argument ever holds one.

use std::fmt::Write as _;

use zefir_domain::SecretValue;
use zefir_domain::backup::{DatabaseAccess, DatabaseEngine};
use zefir_domain::ports::ExecSpec;
use zeroize::Zeroizing;

/// Environment variable carrying the content of the option file.
const OPTIONS: &str = "ZEFIR_DB_OPTIONS";

/// `sh -c WRAPPER zefir <program> <alternative> <arguments>...`: runs the
/// first of the two programs that exists with the option file on descriptor 3.
const WRAPPER: &str = "o=$ZEFIR_DB_OPTIONS; unset ZEFIR_DB_OPTIONS; p=$1; \
command -v \"$p\" >/dev/null 2>&1 || p=$2; shift 2; exec \"$p\" \"$@\" 3<<OPTIONS
$o
OPTIONS
";

/// The last line `mysqldump` and `mariadb-dump` write.
const DUMP_TRAILER: &[u8] = b"-- Dump completed";

/// How much of the end of a dump [`Tools::is_complete`] needs.
pub(super) const TRAILER_BYTES: usize = 256;

/// The programs of an engine, bound to one user and password.
pub(super) struct Tools<'a> {
    pub(super) access: &'a DatabaseAccess,
    pub(super) password: &'a SecretValue,
}

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|a| (*a).to_owned()).collect()
}

impl Tools<'_> {
    fn postgres(&self, argv: Vec<String>) -> ExecSpec {
        ExecSpec {
            argv,
            env: vec![("PGPASSWORD".to_owned(), self.password.clone())],
        }
    }

    /// `program` (or `alternative`), then `option`, which names the option
    /// file, then `argv`.
    fn with_options(
        &self,
        program: &str,
        alternative: &str,
        option: &str,
        argv: Vec<String>,
    ) -> ExecSpec {
        let mut full = args(&["sh", "-c", WRAPPER, "zefir", program, alternative, option]);
        full.extend(argv);
        ExecSpec {
            argv: full,
            env: vec![(OPTIONS.to_owned(), self.options())],
        }
    }

    /// The option file: only the password is in it.
    fn options(&self) -> SecretValue {
        let password = Zeroizing::new(String::from_utf8_lossy(self.password.expose()).into_owned());
        let text = Zeroizing::new(match self.access.engine {
            DatabaseEngine::Mongodb => {
                // A JSON string is a YAML double-quoted scalar.
                format!("password: {}", serde_json::Value::from(password.as_str()))
            }
            _ => format!(
                "[client]\npassword=\"{}\"",
                mysql_escape(&password).as_str()
            ),
        });
        SecretValue::new(text.as_bytes())
    }

    fn mysql(&self, program: &str, alternative: &str, argv: Vec<String>) -> ExecSpec {
        let mut full = args(&["--host=localhost"]);
        full.push(format!("--user={}", self.access.username));
        full.extend(argv);
        // The option file must be the first argument.
        self.with_options(
            program,
            alternative,
            "--defaults-extra-file=/dev/fd/3",
            full,
        )
    }

    fn mongo(&self, program: &str, argv: Vec<String>) -> ExecSpec {
        let mut full = vec![
            format!("--username={}", self.access.username),
            "--authenticationDatabase=admin".to_owned(),
            "--archive".to_owned(),
        ];
        full.extend(argv);
        self.with_options(program, program, "--config=/dev/fd/3", full)
    }

    fn database(&self) -> &str {
        self.access.database_label()
    }

    /// Writes a dump of the database to standard output.
    pub(super) fn dump(&self) -> ExecSpec {
        match self.access.engine {
            DatabaseEngine::Postgres => self.postgres(vec![
                "pg_dump".to_owned(),
                "--format=custom".to_owned(),
                // Zefir compresses the whole stream.
                "--compress=0".to_owned(),
                "--no-password".to_owned(),
                format!("--username={}", self.access.username),
                format!("--dbname={}", self.database()),
            ]),
            DatabaseEngine::Mysql => {
                let mut argv = self.sql_dump();
                argv.insert(0, "--set-gtid-purged=OFF".to_owned());
                self.mysql("mysqldump", "mysqldump", argv)
            }
            DatabaseEngine::Mariadb => self.mysql("mariadb-dump", "mysqldump", self.sql_dump()),
            DatabaseEngine::Mongodb => self.mongo(
                "mongodump",
                match &self.access.database {
                    Some(database) => vec![format!("--db={database}")],
                    None => vec![],
                },
            ),
        }
    }

    fn sql_dump(&self) -> Vec<String> {
        let mut argv = args(&[
            "--single-transaction",
            "--quick",
            "--routines",
            "--triggers",
            "--events",
            "--hex-blob",
            "--no-tablespaces",
            // The dump creates the database, with its character set.
            "--databases",
        ]);
        argv.push(self.database().to_owned());
        argv
    }

    /// Loads a dump from standard input. `database` is the one to fill; only
    /// `PostgreSQL` uses it, since the other dumps name their own.
    pub(super) fn load(&self, database: &str) -> ExecSpec {
        match self.access.engine {
            DatabaseEngine::Postgres => self.postgres(vec![
                "pg_restore".to_owned(),
                "--single-transaction".to_owned(),
                "--exit-on-error".to_owned(),
                "--no-password".to_owned(),
                format!("--username={}", self.access.username),
                format!("--dbname={database}"),
            ]),
            // In binary mode the client obeys no command found in the data.
            DatabaseEngine::Mysql => {
                self.mysql("mysql", "mysql", args(&["--batch", "--binary-mode"]))
            }
            DatabaseEngine::Mariadb => {
                self.mysql("mariadb", "mysql", args(&["--batch", "--binary-mode"]))
            }
            DatabaseEngine::Mongodb => {
                let mut argv = args(&[
                    "--drop",
                    "--stopOnError",
                    "--nsExclude=admin.*",
                    "--nsExclude=config.*",
                    "--nsExclude=local.*",
                ]);
                if let Some(database) = &self.access.database {
                    argv.push(format!("--nsInclude={database}.*"));
                }
                self.mongo("mongorestore", argv)
            }
        }
    }

    /// Runs one SQL text (`PostgreSQL`, `MySQL` or `MariaDB`) and prints its
    /// rows, one per line. `database` is where `PostgreSQL` connects.
    pub(super) fn query(&self, database: &str, sql: &str) -> ExecSpec {
        if self.access.engine == DatabaseEngine::Postgres {
            return self.postgres(vec![
                "psql".to_owned(),
                "--no-psqlrc".to_owned(),
                "--quiet".to_owned(),
                "--tuples-only".to_owned(),
                "--no-align".to_owned(),
                "--no-password".to_owned(),
                "--set=ON_ERROR_STOP=1".to_owned(),
                format!("--username={}", self.access.username),
                format!("--dbname={database}"),
                format!("--command={sql}"),
            ]);
        }
        let mut argv = args(&["--batch", "--skip-column-names"]);
        argv.push(format!("--execute={sql}"));
        let program = if self.access.engine == DatabaseEngine::Mariadb {
            "mariadb"
        } else {
            "mysql"
        };
        self.mysql(program, "mysql", argv)
    }

    /// Checks a dump whose program ended with exit code 0: `size` is its
    /// length and `tail` its end.
    ///
    /// # Errors
    ///
    /// Why it is not good.
    pub(super) fn check_complete(&self, size: u64, tail: &[u8]) -> Result<(), &'static str> {
        if size == 0 {
            return Err("the dump is empty");
        }
        let has_trailer = matches!(
            self.access.engine,
            DatabaseEngine::Mysql | DatabaseEngine::Mariadb
        );
        if has_trailer
            && !tail
                .windows(DUMP_TRAILER.len())
                .any(|window| window == DUMP_TRAILER)
        {
            return Err("the dump was cut: its last line is missing");
        }
        Ok(())
    }

    /// `true` when `MongoDB` found no collection in the named database, which
    /// is not an error for it: a misspelt name would give empty backups.
    pub(super) fn dumped_nothing(&self, stderr: &str) -> bool {
        self.access.engine == DatabaseEngine::Mongodb
            && self.access.database.is_some()
            && !stderr.contains("done dumping")
    }
}

/// Escapes a value for a double-quoted `MySQL` option.
fn mysql_escape(value: &str) -> Zeroizing<String> {
    let mut out = Zeroizing::new(String::with_capacity(value.len() * 2));
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// Asks `MySQL` or `MariaDB` whether a database exists.
pub(super) fn mysql_exists(database: &str) -> String {
    format!("SELECT SCHEMA_NAME FROM information_schema.SCHEMATA WHERE SCHEMA_NAME = '{database}'")
}

/// Drops a `MySQL` or `MariaDB` database, waiting a minute at most for the
/// transactions that use it.
pub(super) fn mysql_drop(database: &str) -> String {
    format!("SET SESSION lock_wait_timeout = 60; DROP DATABASE IF EXISTS `{database}`")
}

/// The SQL of a `PostgreSQL` restore: the backup goes into a new database,
/// which then takes the name of the live one.
pub(super) struct Swap<'a> {
    pub(super) live: &'a str,
    pub(super) new: String,
    pub(super) old: String,
}

impl<'a> Swap<'a> {
    /// The names of a job's temporary databases, from its id.
    pub(super) fn new(live: &'a str, job: zefir_domain::BackupId) -> Self {
        let id = job.as_uuid().simple().to_string();
        // The random end of a UUIDv7.
        let id = &id[id.len() - 12..];
        Self {
            live,
            new: format!("zefir_new_{id}"),
            old: format!("zefir_old_{id}"),
        }
    }

    /// Where to connect while the live database is replaced.
    pub(super) fn maintenance(&self) -> &'static str {
        if self.live == "postgres" {
            "template1"
        } else {
            "postgres"
        }
    }

    /// Describes the live database as JSON; no row when it does not exist.
    pub(super) fn describe(&self) -> String {
        format!(
            "SELECT json_build_object('owner', pg_get_userbyid(datdba), \
             'encoding', pg_encoding_to_char(encoding), 'row', row_to_json(d)) \
             FROM pg_database d WHERE datname = '{}'",
            self.live
        )
    }

    /// Lists which of the three databases exist.
    pub(super) fn list(&self) -> String {
        format!(
            "SELECT datname FROM pg_database WHERE datname IN ('{}', '{}', '{}')",
            self.live, self.new, self.old
        )
    }

    /// Creates the new database like the live one (`described` is what
    /// [`Self::describe`] returned) or, without one, with the server's
    /// defaults and owned by `username`.
    pub(super) fn create(
        &self,
        described: Option<&serde_json::Value>,
        username: &str,
    ) -> Result<String, String> {
        let mut sql = format!("CREATE DATABASE {}", ident(&self.new));
        let Some(described) = described else {
            let _ = write!(sql, " OWNER {} TEMPLATE template0", ident(username));
            return Ok(sql);
        };
        let text = |value: &serde_json::Value| value.as_str().map(str::to_owned);
        let row = &described["row"];
        let required = |name: &str, value: Option<String>| {
            value.ok_or_else(|| format!("the server did not report the {name} of the database"))
        };
        let owner = required("owner", text(&described["owner"]))?;
        let encoding = required("encoding", text(&described["encoding"]))?;
        let collate = required("collation", text(&row["datcollate"]))?;
        let ctype = required("character type", text(&row["datctype"]))?;
        let _ = write!(
            sql,
            " OWNER {} TEMPLATE template0 ENCODING {} LC_COLLATE {} LC_CTYPE {}",
            ident(&owner),
            literal(&encoding),
            literal(&collate),
            literal(&ctype)
        );
        // PostgreSQL 15 and 16 call it `daticulocale`, 17 and later `datlocale`.
        let locale = text(&row["datlocale"]).or_else(|| text(&row["daticulocale"]));
        match (row["datlocprovider"].as_str(), locale) {
            (Some("i"), Some(locale)) => {
                let _ = write!(sql, " LOCALE_PROVIDER icu ICU_LOCALE {}", literal(&locale));
                if let Some(rules) = text(&row["daticurules"]) {
                    let _ = write!(sql, " ICU_RULES {}", literal(&rules));
                }
            }
            (Some("b"), Some(locale)) => {
                let _ = write!(
                    sql,
                    " LOCALE_PROVIDER builtin BUILTIN_LOCALE {}",
                    literal(&locale)
                );
            }
            (Some("c") | None, _) => {}
            (Some(provider), _) => {
                return Err(format!(
                    "the database uses a locale provider (`{provider}`) Zefir does not know"
                ));
            }
        }
        Ok(sql)
    }

    /// Closes the live database to new connections, or opens it again.
    pub(super) fn allow_connections(&self, allow: bool) -> String {
        format!(
            "ALTER DATABASE {} WITH ALLOW_CONNECTIONS {allow}",
            ident(self.live)
        )
    }

    /// Ends the connections to a database.
    pub(super) fn terminate(database: &str) -> String {
        format!(
            "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity \
             WHERE datname = '{database}' AND pid <> pg_backend_pid()"
        )
    }

    /// Puts the new database in place of the live one, all or nothing.
    pub(super) fn swap(&self) -> String {
        format!(
            "BEGIN; ALTER DATABASE {live} RENAME TO {old}; \
             ALTER DATABASE {new} RENAME TO {live}; COMMIT",
            live = ident(self.live),
            old = ident(&self.old),
            new = ident(&self.new)
        )
    }

    /// Gives a database (one of the temporary ones) the live name.
    pub(super) fn name_live(&self, database: &str) -> String {
        format!(
            "ALTER DATABASE {} RENAME TO {}",
            ident(database),
            ident(self.live)
        )
    }

    /// Drops a temporary database.
    pub(super) fn drop(database: &str) -> String {
        format!("DROP DATABASE IF EXISTS {}", ident(database))
    }
}

/// Quotes a `PostgreSQL` identifier.
fn ident(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// Quotes a `PostgreSQL` string.
fn literal(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;
    use zefir_domain::backup::DatabaseIdent;
    use zefir_domain::{BackupId, EnvKey};

    use super::*;

    const PASSWORD: &str = "p\"a\\s#s'$HOME`id`\n";

    fn access(engine: DatabaseEngine, database: Option<&str>) -> DatabaseAccess {
        DatabaseAccess {
            engine,
            database: database.map(|d| DatabaseIdent::new(d).unwrap()),
            username: DatabaseIdent::new("root").unwrap(),
            password_key: EnvKey::new("PASSWORD").unwrap(),
        }
    }

    fn env(spec: &ExecSpec) -> (&str, &str) {
        assert_eq!(spec.env.len(), 1);
        let (key, value) = &spec.env[0];
        (key, std::str::from_utf8(value.expose()).unwrap())
    }

    #[test]
    fn no_argument_holds_the_password() {
        let password = SecretValue::new("hunter2");
        for engine in DatabaseEngine::ALL {
            let access = access(engine, Some("app"));
            let tools = Tools {
                access: &access,
                password: &password,
            };
            for spec in [
                tools.dump(),
                tools.load("app"),
                tools.query("app", "SELECT 1"),
            ] {
                assert!(
                    !spec.argv.iter().any(|a| a.contains("hunter2")),
                    "{engine}: {:?}",
                    spec.argv
                );
                assert!(env(&spec).1.contains("hunter2"));
            }
        }
    }

    #[test]
    fn option_files_quote_the_password() {
        let password = SecretValue::new(PASSWORD);
        let mysql = access(DatabaseEngine::Mysql, Some("app"));
        let spec = Tools {
            access: &mysql,
            password: &password,
        }
        .dump();
        assert_eq!(
            env(&spec),
            (OPTIONS, "[client]\npassword=\"p\\\"a\\\\s#s'$HOME`id`\\n\"")
        );
        let program = spec.argv.iter().position(|a| a == "mysqldump").unwrap();
        assert_eq!(
            spec.argv[program + 2],
            "--defaults-extra-file=/dev/fd/3",
            "it must be the first option"
        );
        let mongo = access(DatabaseEngine::Mongodb, None);
        let spec = Tools {
            access: &mongo,
            password: &password,
        }
        .dump();
        assert_eq!(
            env(&spec),
            (OPTIONS, "password: \"p\\\"a\\\\s#s'$HOME`id`\\n\"")
        );
        assert!(!spec.argv.iter().any(|a| a.starts_with("--db")));
        let postgres = access(DatabaseEngine::Postgres, Some("app"));
        let spec = Tools {
            access: &postgres,
            password: &password,
        }
        .dump();
        assert_eq!(env(&spec), ("PGPASSWORD", PASSWORD));
    }

    #[test]
    fn a_dump_must_be_whole() {
        let password = SecretValue::new("x");
        for engine in DatabaseEngine::ALL {
            let access = access(engine, Some("app"));
            let tools = Tools {
                access: &access,
                password: &password,
            };
            assert!(tools.check_complete(0, b"").is_err());
            let cut = tools.check_complete(9, b"INSERT IN");
            let sql = matches!(engine, DatabaseEngine::Mysql | DatabaseEngine::Mariadb);
            assert_eq!(cut.is_err(), sql, "{engine}");
            let tail = b";\n-- Dump completed on 2026-12-28  3:00:00\n";
            assert!(tools.check_complete(99, tail).is_ok());
        }
    }

    #[test]
    fn mongodb_never_restores_the_servers_own_databases() {
        let password = SecretValue::new("x");
        let access = access(DatabaseEngine::Mongodb, Some("app"));
        let spec = Tools {
            access: &access,
            password: &password,
        }
        .load("app");
        for expected in ["--drop", "--nsExclude=admin.*", "--nsInclude=app.*"] {
            assert!(spec.argv.iter().any(|a| a == expected), "{expected}");
        }
    }

    #[test]
    fn a_new_database_is_created_like_the_live_one() {
        let swap = Swap::new("app", BackupId::generate());
        let new = &swap.new;
        assert_eq!(
            swap.create(None, "app").unwrap(),
            format!("CREATE DATABASE \"{new}\" OWNER \"app\" TEMPLATE template0")
        );
        let base = format!(
            "CREATE DATABASE \"{new}\" OWNER \"o\"\"x\" TEMPLATE template0 ENCODING 'UTF8' \
             LC_COLLATE 'en_US.utf8' LC_CTYPE 'C'"
        );
        let described = |mut row: serde_json::Value| {
            row["datcollate"] = json!("en_US.utf8");
            row["datctype"] = json!("C");
            json!({"owner": "o\"x", "encoding": "UTF8", "row": row})
        };
        for (row, suffix) in [
            // PostgreSQL 14, 18 with libc, 16 with ICU, 18 with ICU and built in.
            (json!({}), ""),
            (json!({"datlocprovider": "c", "datlocale": null}), ""),
            (
                json!({"datlocprovider": "i", "daticulocale": "es"}),
                " LOCALE_PROVIDER icu ICU_LOCALE 'es'",
            ),
            (
                json!({"datlocprovider": "i", "datlocale": "es", "daticurules": "&a < 'g'"}),
                " LOCALE_PROVIDER icu ICU_LOCALE 'es' ICU_RULES '&a < ''g'''",
            ),
            (
                json!({"datlocprovider": "b", "datlocale": "C.UTF-8"}),
                " LOCALE_PROVIDER builtin BUILTIN_LOCALE 'C.UTF-8'",
            ),
        ] {
            assert_eq!(
                swap.create(Some(&described(row)), "app").unwrap(),
                format!("{base}{suffix}")
            );
        }
        assert!(
            swap.create(Some(&described(json!({"datlocprovider": "z"}))), "app")
                .is_err()
        );
        assert!(swap.create(Some(&json!({})), "app").is_err());
    }

    #[test]
    fn temporary_names_are_valid_and_belong_to_one_job() {
        let (a, b) = (BackupId::generate(), BackupId::generate());
        let swap = Swap::new("app", a);
        assert!(DatabaseIdent::new(swap.new.as_str()).is_ok());
        assert_eq!(swap.new, Swap::new("app", a).new);
        assert_ne!(swap.new, Swap::new("app", b).new);
        assert_ne!(swap.new, swap.old);
        assert_eq!(swap.maintenance(), "postgres");
        assert_eq!(Swap::new("postgres", a).maintenance(), "template1");
    }
}
