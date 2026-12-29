//! One running job: dumping a database, or replacing it with a stored dump.

use std::collections::BTreeSet;
use std::time::Duration;

use futures_util::StreamExt as _;
use tokio::time::{Instant, timeout_at};
use tracing::warn;
use zefir_domain::SecretValue;
use zefir_domain::backup::{
    BackupKey, DatabaseEngine, JOB_TIME_LIMIT, JobPhase, RestoreBackup, SafetyBackup, StoredObject,
};
use zefir_domain::output::output_tail;
use zefir_domain::ports::{
    BackupJobRecord, BackupStore, BackupUpload, ByteStream, EXEC_STDERR_TAIL_BYTES, ExecEvent,
    ExecOutput, ExecSpec, RuntimeError, VerifiedBackup,
};
use zeroize::Zeroizing;

use super::engine::{self, Swap, TRAILER_BYTES, Tools};
use super::{BackupRunner, Request, safety_note};
use crate::ServiceDefinition;

/// Why a job failed, in words for the user.
type Failure = String;

/// The most rows of a query that are read.
const MAX_QUERY_BYTES: usize = 1 << 20;

/// The most of a program's errors that is shown.
const ERROR_LINES: usize = 20;
const ERROR_BYTES: usize = 2 * 1024;

/// How many times databases other clients keep connecting to are renamed or
/// dropped, and the wait in between.
const SWAP_ATTEMPTS: u32 = 10;
const SWAP_WAIT: Duration = Duration::from_secs(1);

/// The time left to put things in order after the time limit.
const TIDY_LIMIT: Duration = Duration::from_mins(10);

/// How a `PostgreSQL` swap ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Swapped {
    /// The restored database is live.
    Yes,
    /// The live database is the one it was.
    No,
}

fn text(err: impl std::fmt::Display) -> Failure {
    err.to_string()
}

pub(super) struct Job<'a> {
    runner: &'a BackupRunner,
    def: ServiceDefinition,
    record: BackupJobRecord,
    container: String,
    password: SecretValue,
    /// Every secret of the service, only to hide them in errors.
    secrets: Vec<Zeroizing<String>>,
    deadline: Instant,
}

impl<'a> Job<'a> {
    pub(super) fn new(
        runner: &'a BackupRunner,
        def: ServiceDefinition,
        record: BackupJobRecord,
    ) -> Self {
        Self {
            runner,
            def,
            record,
            container: String::new(),
            password: SecretValue::new(Vec::new()),
            secrets: Vec::new(),
            deadline: Instant::now() + JOB_TIME_LIMIT,
        }
    }

    pub(super) fn into_record(self) -> BackupJobRecord {
        self.record
    }

    pub(super) async fn execute(&mut self, request: &Request) -> Result<(), Failure> {
        let store = self
            .runner
            .ports
            .stores
            .open(request.target())
            .map_err(text)?;
        self.prepare().await?;
        match request {
            Request::Run(run) => {
                self.enter(JobPhase::Dumping).await?;
                let object = self
                    .dump(store.as_ref(), &run.key, run.previous_size, true)
                    .await?;
                self.record.job.object = Some(object);
                Ok(())
            }
            Request::Restore(restore) => self.restore(store.as_ref(), restore).await,
        }
    }

    /// Finds the live container and opens the password.
    async fn prepare(&mut self) -> Result<(), Failure> {
        let instance = self
            .runner
            .manager
            .instance(&self.def)
            .await
            .map_err(text)?;
        self.container = instance
            .ok_or_else(|| format!("service `{}` is not deployed", self.def.service.name))?
            .container;
        let cipher = &self.runner.ports.cipher;
        for (key, secret) in &self.def.secrets {
            let opened = cipher
                .open(&secret.sealed, &secret.scope.associated_data(key))
                .map_err(|e| format!("secret `{key}`: {e}"));
            let is_password = *key == self.record.access.password_key;
            let Ok(value) = opened else {
                // Another secret only matters for hiding it.
                if is_password {
                    opened?;
                }
                continue;
            };
            let Ok(plain) = std::str::from_utf8(value.expose()) else {
                if is_password {
                    return Err(format!("secret `{key}` is not valid UTF-8"));
                }
                continue;
            };
            self.secrets.push(Zeroizing::new(plain.to_owned()));
            if is_password {
                self.password = value;
            }
        }
        if self.password.expose().is_empty() {
            return Err(format!(
                "secret `{}` has no value",
                self.record.access.password_key
            ));
        }
        Ok(())
    }

    fn tools(&self) -> Tools<'_> {
        Tools {
            access: &self.record.access,
            password: &self.password,
        }
    }

    fn database(&self) -> &str {
        self.record.access.database_label()
    }

    async fn persist(&self) -> Result<(), Failure> {
        let jobs = &self.runner.ports.jobs;
        jobs.update(&self.record)
            .await
            .map_err(|e| format!("the job could not be recorded: {e}"))
    }

    async fn enter(&mut self, phase: JobPhase) -> Result<(), Failure> {
        self.record.job.enter(phase, self.runner.ports.clock.now());
        self.persist().await?;
        self.runner.report(&self.record.job).await;
        Ok(())
    }

    // --- Programs ---------------------------------------------------------

    async fn exec(&self, spec: ExecSpec, stdin: Option<ByteStream>) -> Result<ExecOutput, Failure> {
        let started = self.runner.ports.exec.exec(&self.container, spec, stdin);
        match timeout_at(self.deadline, started).await {
            Ok(Ok(output)) => Ok(output),
            Ok(Err(RuntimeError::Conflict(_) | RuntimeError::NotFound(_))) => Err(format!(
                "service `{}` is not running: start it first",
                self.def.service.name
            )),
            Ok(Err(err)) => Err(text(err)),
            Err(_) => Err(out_of_time()),
        }
    }

    async fn next(&self, output: &mut ExecOutput) -> Result<ExecEvent, Failure> {
        match timeout_at(self.deadline, output.next()).await {
            Ok(Some(Ok(event))) => Ok(event),
            Ok(Some(Err(err))) => Err(text(err)),
            Ok(None) => Err("the output of the program was cut".to_owned()),
            Err(_) => Err(out_of_time()),
        }
    }

    /// Explains a program that failed, hiding every secret of the service.
    fn check_exit(&self, program: &str, code: i64, stderr: &str) -> Result<(), Failure> {
        if code == 0 {
            return Ok(());
        }
        let mut lines: Vec<String> = stderr.lines().map(str::to_owned).collect();
        // The first line of a full tail may start in the middle of a secret,
        // where it could not be recognized.
        if stderr.len() >= EXEC_STDERR_TAIL_BYTES && !lines.is_empty() {
            lines.remove(0);
        }
        let said = output_tail(&lines, &self.secrets, ERROR_LINES, ERROR_BYTES)
            .map_or_else(String::new, |said| format!(": {said}"));
        Err(if code == 126 || code == 127 {
            format!("the image has no usable `{program}`{said}")
        } else {
            format!("`{program}` failed with exit code {code}{said}")
        })
    }

    /// Runs one SQL text and returns its rows.
    async fn query(&self, database: &str, sql: &str) -> Result<String, Failure> {
        let spec = self.tools().query(database, sql);
        let program = program(&spec);
        let mut output = self.exec(spec, None).await?;
        let mut rows = Vec::new();
        loop {
            match self.next(&mut output).await? {
                ExecEvent::Stdout(bytes) => rows.extend(bytes),
                ExecEvent::Exited { code, stderr } => {
                    self.check_exit(&program, code, &stderr)?;
                    return Ok(String::from_utf8_lossy(&rows).trim().to_owned());
                }
            }
            if rows.len() > MAX_QUERY_BYTES {
                return Err(format!("`{program}` answered more than expected"));
            }
        }
    }

    // --- Backup -----------------------------------------------------------

    /// Dumps the database to `key`. With `strict`, a `MongoDB` database that
    /// does not exist is an error instead of an empty archive.
    async fn dump(
        &mut self,
        store: &dyn BackupStore,
        key: &BackupKey,
        previous_size: Option<u64>,
        strict: bool,
    ) -> Result<StoredObject, Failure> {
        let mut upload = store.begin(key, previous_size).await.map_err(text)?;
        let recorded = match upload.upload_id() {
            Some(id) => {
                self.record.upload = Some((key.clone(), id));
                self.persist().await
            }
            None => Ok(()),
        };
        let written = match recorded {
            Ok(()) => self.write_dump(upload.as_mut(), strict).await,
            Err(err) => Err(err),
        };
        let stored = match written {
            Ok(()) => upload.commit().await.map_err(text),
            Err(err) => {
                match upload.abort().await {
                    Ok(()) => self.record.upload = None,
                    // Its id stays recorded: the next job tries again.
                    Err(err) => {
                        warn!(job = %self.record.job.id, error = %err, "could not discard an upload");
                    }
                }
                Err(err)
            }
        }?;
        self.record.upload = None;
        Ok(stored)
    }

    async fn write_dump(&self, upload: &mut dyn BackupUpload, strict: bool) -> Result<(), Failure> {
        let tools = self.tools();
        let spec = tools.dump();
        let program = program(&spec);
        let mut output = self.exec(spec, None).await?;
        let mut size = 0_u64;
        let mut tail = Vec::new();
        loop {
            match self.next(&mut output).await? {
                ExecEvent::Stdout(bytes) => {
                    size += bytes.len() as u64;
                    tail.extend_from_slice(&bytes[bytes.len().saturating_sub(TRAILER_BYTES)..]);
                    let excess = tail.len().saturating_sub(TRAILER_BYTES);
                    tail.drain(..excess);
                    upload.write(bytes).await.map_err(text)?;
                }
                ExecEvent::Exited { code, stderr } => {
                    self.check_exit(&program, code, &stderr)?;
                    tools.check_complete(size, &tail)?;
                    if strict && tools.dumped_nothing(&stderr) {
                        return Err(format!(
                            "the database `{}` does not exist or has no collections",
                            self.database()
                        ));
                    }
                    return Ok(());
                }
            }
        }
    }

    // --- Restore ----------------------------------------------------------

    async fn restore(
        &mut self,
        store: &dyn BackupStore,
        request: &RestoreBackup,
    ) -> Result<(), Failure> {
        self.enter(JobPhase::Verifying).await?;
        // Everything about the stored backup is checked before anything
        // about the database changes.
        let backup = timeout_at(self.deadline, store.fetch(&request.object))
            .await
            .map_err(|_| out_of_time())?
            .map_err(text)?;
        let described = self.describe().await?;
        if let Some(safety) = &request.safety
            && described.is_some()
        {
            self.enter(JobPhase::SafetyBackup).await?;
            let object = self
                .dump(store, &safety.key, Some(request.object.size), false)
                .await
                .map_err(|e| format!("the safety backup failed, so nothing was restored: {e}"))?;
            self.record.job.safety = Some(SafetyBackup {
                id: safety.id,
                object,
            });
        }
        self.enter(JobPhase::Restoring).await?;
        match self.record.access.engine {
            DatabaseEngine::Postgres => {
                self.restore_postgres(backup.as_ref(), described.as_deref().unwrap_or_default())
                    .await
            }
            DatabaseEngine::Mysql | DatabaseEngine::Mariadb => {
                self.restore_mysql(backup.as_ref()).await.map_err(|e| {
                    format!(
                        "{e}. The database `{}` is incomplete: {}",
                        self.database(),
                        safety_note(&self.record.job)
                    )
                })
            }
            DatabaseEngine::Mongodb => {
                let database = self.database().to_owned();
                self.load(&database, backup.as_ref()).await.map_err(|e| {
                    format!(
                        "{e}. Some collections may be replaced and others not: {}",
                        safety_note(&self.record.job)
                    )
                })
            }
        }
    }

    /// What the server says about the live database; `None` when it does not
    /// exist, so there is nothing to save before restoring.
    async fn describe(&self) -> Result<Option<String>, Failure> {
        let database = self.database();
        let answer = match self.record.access.engine {
            DatabaseEngine::Postgres => {
                let swap = Swap::new(database, self.record.job.id);
                self.query(swap.maintenance(), &swap.describe()).await?
            }
            DatabaseEngine::Mysql | DatabaseEngine::Mariadb => {
                self.query(database, &engine::mysql_exists(database))
                    .await?
            }
            // Its dump of nothing is an empty archive, which is harmless.
            DatabaseEngine::Mongodb => return Ok(Some(String::new())),
        };
        Ok(Some(answer).filter(|answer| !answer.is_empty()))
    }

    /// Feeds a stored dump to the engine's restore program.
    async fn load(&self, database: &str, backup: &dyn VerifiedBackup) -> Result<(), Failure> {
        let spec = self.tools().load(database);
        let program = program(&spec);
        let mut output = self.exec(spec, Some(backup.read())).await?;
        loop {
            if let ExecEvent::Exited { code, stderr } = self.next(&mut output).await? {
                return self.check_exit(&program, code, &stderr);
            }
        }
    }

    async fn restore_mysql(&self, backup: &dyn VerifiedBackup) -> Result<(), Failure> {
        let database = self.database();
        self.query(database, &engine::mysql_drop(database)).await?;
        self.load(database, backup).await
    }

    /// Restores into a new database and swaps the names, so the live one is
    /// untouched until the restored one is whole.
    async fn restore_postgres(
        &mut self,
        backup: &dyn VerifiedBackup,
        described: &str,
    ) -> Result<(), Failure> {
        let live = self.database().to_owned();
        let swap = Swap::new(&live, self.record.job.id);
        let described: Option<serde_json::Value> = if described.is_empty() {
            None
        } else {
            let parsed = serde_json::from_str(described);
            Some(parsed.map_err(|e| format!("the server described the database badly: {e}"))?)
        };
        let create = swap.create(described.as_ref(), self.record.access.username.as_str())?;
        self.record.needs_cleanup = true;
        self.persist().await?;
        let filled = async {
            self.query(swap.maintenance(), &create).await?;
            self.load(&swap.new, backup).await
        }
        .await;
        let swapped = match filled {
            Ok(()) => {
                self.enter(JobPhase::Swapping).await?;
                self.swap(&swap, described.is_some()).await
            }
            Err(err) => Err(err),
        };
        // Whatever happened, the server's own list of databases tells the
        // outcome: the answer to the swap may have been lost.
        self.deadline = self.deadline.max(Instant::now() + TIDY_LIMIT);
        match (swapped, self.settle(&swap, described.is_some()).await) {
            (Ok(()), Ok(_)) | (Err(_), Ok(Swapped::Yes)) => Ok(()),
            (Err(err), Ok(Swapped::No)) => Err(format!("{err}. The live database was not touched")),
            (Ok(()), Err(err)) => {
                warn!(job = %self.record.job.id, reason = err, "restored, but a temporary database is left");
                Ok(())
            }
            (Err(err), Err(tidy)) => Err(format!(
                "{err}. The live database is either as it was or completely restored, but it may \
                 refuse connections until the restore is tidied up, which is tried every minute: \
                 {tidy}"
            )),
        }
    }

    /// Gives the restored database the live name.
    async fn swap(&self, swap: &Swap<'_>, live_exists: bool) -> Result<(), Failure> {
        let maintenance = swap.maintenance();
        if !live_exists {
            let steps = [Swap::terminate(&swap.new), swap.name_live(&swap.new)];
            return self.retrying(maintenance, &steps).await;
        }
        self.query(maintenance, &swap.allow_connections(false))
            .await?;
        let steps = [
            Swap::terminate(swap.live),
            Swap::terminate(&swap.new),
            swap.swap(),
        ];
        self.retrying(maintenance, &steps).await
    }

    /// Runs SQL texts in order, all of them again while other connections get
    /// in the way.
    async fn retrying(&self, database: &str, steps: &[String]) -> Result<(), Failure> {
        let mut tries = 1;
        loop {
            match self.query_all(database, steps).await {
                Ok(()) => return Ok(()),
                Err(err) if tries >= SWAP_ATTEMPTS => return Err(err),
                Err(_) => tries += 1,
            }
            tokio::time::sleep(SWAP_WAIT).await;
        }
    }

    async fn query_all(&self, database: &str, steps: &[String]) -> Result<(), Failure> {
        for sql in steps {
            self.query(database, sql).await?;
        }
        Ok(())
    }

    /// Looks at which databases exist, drops the temporary ones and opens the
    /// live one again. `live_existed` tells whether there was a live database
    /// before the restore. Safe to repeat at any time, also after a crash.
    async fn settle(&mut self, swap: &Swap<'_>, live_existed: bool) -> Result<Swapped, Failure> {
        let maintenance = swap.maintenance();
        let names = self.query(maintenance, &swap.list()).await?;
        let names: BTreeSet<&str> = names.lines().map(str::trim).collect();
        let (live, old, new) = (
            names.contains(swap.live),
            names.contains(swap.old.as_str()),
            names.contains(swap.new.as_str()),
        );
        let outcome = if old && live {
            // The swap is one transaction: with both present, the live one is
            // the restored one.
            Swapped::Yes
        } else {
            if old {
                self.query(maintenance, &swap.name_live(&swap.old)).await?;
            }
            if live || old {
                self.query(maintenance, &swap.allow_connections(true))
                    .await?;
            }
            // Without a live database before, the new one took its name.
            if live && !live_existed {
                Swapped::Yes
            } else {
                Swapped::No
            }
        };
        for (exists, name) in [(old && live, &swap.old), (new, &swap.new)] {
            if exists {
                self.retrying(maintenance, &[Swap::terminate(name), Swap::drop(name)])
                    .await?;
            }
        }
        self.record.needs_cleanup = false;
        Ok(outcome)
    }

    /// Removes the temporary databases an interrupted restore left.
    pub(super) async fn finish_swap(&mut self) -> Result<(), Failure> {
        if self.record.access.engine != DatabaseEngine::Postgres {
            return Ok(());
        }
        self.deadline = Instant::now() + TIDY_LIMIT;
        self.prepare().await?;
        let live = self.database().to_owned();
        let swap = Swap::new(&live, self.record.job.id);
        self.settle(&swap, true).await.map(drop)
    }
}

/// The program a command runs: the wrapper names it as its first argument.
fn program(spec: &ExecSpec) -> String {
    let index = if spec.argv.first().is_some_and(|a| a == "sh") {
        4
    } else {
        0
    };
    spec.argv.get(index).cloned().unwrap_or_default()
}

fn out_of_time() -> Failure {
    format!(
        "it took more than {} hours",
        JOB_TIME_LIMIT.as_secs() / 3_600
    )
}
