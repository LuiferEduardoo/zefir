# 0011 — Database backups

**Status: APPROVED (2026-12-28) by the owner, including destructive MySQL/MariaDB restores with a safety backup, unencrypted dumps, and backups outliving their service. Second of four plans: user roles (0010), backups, path-based routing (0012), Docker Compose import (0013). Implemented (units 1 to 7).**

## Context

Zefir deploys databases but never backs them up. What exists (read on
2026-12-28, commit `50c6b91`):

- **Engine**: nothing records it. `Service.connection` is set only by the
  catalog, uses scheme `mysql` for both MySQL and MariaDB, names the
  *application* user, and never reaches agents.
- **Runtime port** (`crates/zefir-domain/src/ports/runtime.rs`): no exec. `logs()`
  is line-split, lossy UTF-8. Exec exists only in the migration and discovery
  adapters, buffered in memory up to 16 MiB.
- **bollard 0.22** (crate source): exec output arrives as frames with a binary
  payload of declared length, so bytes are intact; the client timeout covers the
  response headers, not the stream; `inspect_exec` returns the exit code.
- **Commands** (`crates/zefir-agent/src/remote/executor.rs`): each command id runs
  once and its *reply* is recorded; the command body is not stored. A command
  waits 2 minutes for its reply (1 hour for a deploy).
- **Outbox**: durable, ordered, acknowledged; deployments are evicted last.
- **Capabilities**: `Hello.capabilities`; an agent logs and skips a command it
  cannot decode, so a new command must be gated.
- **Hardened units**: `ProtectSystem=strict`, writable `/var/lib/zefir` and
  `/run/zefir`, `UMask=0077`. `BindPolicy` already refuses to mount
  `/var/lib/zefir` into a service.
- **Alerts**: `alerts.kind` has a `CHECK` list, so a new kind rebuilds the table.
- **S3**: no crate in the tree. `reqwest` (no redirects where credentials
  travel), `flate2`, `sha2` and `aws-lc-rs` are.

### Tried before writing this plan

On throwaway containers without network (`postgres:18`, `mongo:7`, `mysql:8`,
`mariadb:10.4`):

- `pg_dump` over the container's Unix socket, restore into a new database and a
  rename swap leave exactly the backed-up state: a table created after the
  backup is gone. A truncated archive makes `pg_restore` exit 1.
- `mysqldump --defaults-extra-file=/dev/fd/3` and
  `mongodump --config /dev/fd/3` read the password from a here-document,
  including a password with `#` and `"`, while stdin stays free for a restore.

## Scope

In scope: PostgreSQL, MySQL, MariaDB and MongoDB; manual, daily or weekly
backups with retention; restore; an alert when a backup fails; local or
S3-compatible destinations; each node writes its own backups directly.

Out of scope: volumes, Redis, ClickHouse; backups while the Control Plane is
down (it owns the schedule); point-in-time recovery; downloading through the
dashboard (the bytes would cross the Control Plane); client-side encryption;
importing dumps Zefir did not make; backing up `cp.db`.

## Design

### Policies and engines

A **backup policy** belongs to a service and says what to dump, where to and
when: `engine`, `database`, `username`, `password_key`, `destination`,
`schedule`, `keep`. A service may have several (one per database).

- The engine is an **explicit field of the policy**, not of the service, so
  nothing changes in the agent's desired state. The API suggests values from the
  image repository (`postgres`, `pgvector/pgvector`, `mysql`, `mariadb`,
  `mongo`) and the well-known variables (`POSTGRES_USER`, `POSTGRES_DB`,
  `MARIADB_DATABASE`, …). A suggestion is never applied silently: a wrong guess
  between MySQL and MariaDB would only show when it is too late.
- `password_key` names a secret the service already receives. Defaults:
  `POSTGRES_PASSWORD`; user `root` with `MYSQL_ROOT_PASSWORD` or
  `MARIADB_ROOT_PASSWORD` (the application user cannot dump routines, nor
  restore definers); `MONGO_INITDB_ROOT_PASSWORD`. A password in a plain
  variable is refused with the advice to make it a secret.
- `database` is required except for MongoDB, where empty means every database
  but `admin`, `config` and `local`. **Only that database is saved**: roles,
  users and other databases are not. The dashboard says so.
- User and database names are limited to `[A-Za-z0-9_][A-Za-z0-9_-]{0,62}`:
  they never start with `-` and need no quoting beyond the engine's identifier
  quotes.

### Dump

Exec in the **running** container of the service, not an ephemeral one: the
tool always matches the server version, no image is pulled, and no extra
container joins the network. A stopped or shed service fails with a clear reason.

| Engine | Command | Notes |
|---|---|---|
| PostgreSQL | `pg_dump --format=custom --compress=0` | consistent snapshot |
| MySQL | `mysqldump --single-transaction --quick --routines --triggers --events --hex-blob --no-tablespaces --set-gtid-purged=OFF` | consistent for InnoDB only |
| MariaDB | `mariadb-dump` (else `mysqldump`), same without the GTID option | consistent for InnoDB only |
| MongoDB | `mongodump --archive` | not a point-in-time snapshot while writes continue |

New domain port `ContainerExec`: argv, environment, optional stdin stream;
yields stdout chunks, then the exit code and the last 8 KiB of stderr. It only
works on managed containers.

**Credentials**: the agent opens the sealed secret it already holds and passes
it in the exec environment (`PGPASSWORD`; for the others the content of an
option file). A constant `sh` wrapper feeds that content on descriptor 3. Argv,
Docker's exec events and `inspect` never contain it. Errors go through
`output_tail`, which redacts the service's secrets. The container's environment
already holds the same password, so nothing new is exposed inside it.

A backup is good only if the exit code is 0, the stream ended cleanly, it is not
empty and, for MySQL and MariaDB, it ends with the `Dump completed` line.

### Storage

stdout → gzip → SHA-256 of the stored bytes → destination, with compression on the blocking pool and bounded
channels. Name: `<project>/<service>/<database>/<UTC time>-<backup id>.<pgdump|sql|archive>.gz`
under the prefix, so it is recognizable without Zefir.

- **Local**: `<data_dir>/backups/…`, directories `0700`, files `0600`. Written
  as `.partial`, synced, renamed, directory synced: a file with its final name
  is complete. Refused below 1 GiB free or twice the previous size, and aborted
  if free space falls under 512 MiB. The dashboard warns that a local copy does
  not survive the loss of the server.
- **S3**: always a multipart upload, invisible until `Complete`, which is sent
  only after the dump is known good; otherwise `Abort`. Parts of 16 MiB (equal
  sizes, as some providers require), one in flight, three attempts each: about
  32 MiB of memory and a limit of 156 GiB compressed, reported as such. The size
  is checked with `HEAD`.
- **Client**: `rusty-s3` 0.12 (default features off; `aws-lc-rs` and `xml`) on
  our `reqwest`. It only signs and parses, and its tests include AWS's published
  vectors. `object_store` and `aws-sigv4` bring a second HTTP stack or a large
  tree; writing SigV4 ourselves gains nothing. It signs URLs, valid for minutes
  here, so errors use `without_url()` and URLs are never logged.
- **Destinations** need `https`, no user info, query or path; no redirects;
  `path` (default) or `virtual_host` addressing; a bucket, region and prefix.

**No encryption by Zefir.** Dumps are stored readable: `0600` on the node, or
under the provider's encryption. A key kept only on the lost server would make
the backups useless. The documentation states that whoever reads the bucket
reads the data.

### Destinations and their credentials

Local is built in. An S3 destination stores its secret key sealed, with
associated data binding it to the id, endpoint, bucket and access key: changing
any of them requires entering the secret again, so it cannot be redirected to
another server. The API never returns it. It travels inside the command over
mutual TLS, is wrapped in a zeroizing type and is never written on the node.

### Jobs

New capability `backups`; a node without it is refused (`409`, "update the
agent"). Three commands:

- `run_backup` and `restore_backup` persist a job and reply at once. Progress
  and result return as a `BackupJob` outbox entry, evicted last like
  deployments; the embedded agent reports through the same port to the database.
- `delete_backup` removes one object by its recorded key. Missing is success.

The job id is the primary key on both sides, so a command sent twice starts one
job. A node runs one job at a time. A job and a deployment of the same service
exclude each other, and a service with a job is neither shed nor auto-restarted.
A job ends after 6 hours.

**Crashes.** At startup an agent marks its unfinished jobs failed, removes
`.partial` files and drops leftover restore databases. An interrupted S3 upload
is aborted by the next job for that destination, the first moment the node has
credentials again; the docs also recommend a bucket lifecycle rule. The Control
Plane fails a job it has not heard about for 7 hours.

### Schedule

`manual`, `daily HH:MM` or `weekly <day> HH:MM`, in **UTC** like the maintenance
window; the dashboard also shows local time. A loop checks `next_run_at` every
minute. After downtime a missed run happens **once**, then the schedule goes on.
If the node is offline the run waits one hour, then fails and alerts.

A service placed on several nodes holds independent databases: a policy makes
one backup per node, each recorded with its node.

### Retention

`keep` (1–365, default 7) counts **successful scheduled** backups per policy and
node. Older ones are deleted only after a new success, so the last good backup is
never removed by retention, however many runs fail. Only recorded keys are
deleted; Zefir never lists and deletes. Manual and pre-restore backups stay until
an administrator deletes them. A failed deletion is retried and shown.

Deleting a service or project removes its policies and **keeps its backups**, as
volumes are kept today; rows hold the project and service names. A destination in
use cannot be deleted (`409`). A local backup on a revoked node can only be
forgotten.

### Restore

Administrators only. From any successful backup into a service with the same
engine: the original by default, or another, which is how the data of a deleted
service is recovered. A local backup can only be restored on its own node.

1. Download if needed to a temporary file and check **size, SHA-256 and gzip**
   before touching the database.
2. Unless declined, make a **safety backup** of the current database to the same
   destination. If it fails, nothing is restored.
3. Restore:

| Engine | Method | If it fails |
|---|---|---|
| PostgreSQL | Into a new database (same owner, encoding and locale) in one transaction; then connections are closed and the names swapped in one transaction; then the old one is dropped | The live database is untouched |
| MySQL, MariaDB | Drop and create the database, then load | **The database is left incomplete**; the job says so and names the safety backup |
| MongoDB | `mongorestore --drop` | Some collections may be replaced and others not |

PostgreSQL, MySQL and MariaDB end exactly as they were at the backup. MongoDB
replaces the collections in the backup and leaves collections created later.
PostgreSQL needs free space for a second copy, and settings or grants made on the
database itself (`ALTER DATABASE … SET`, `GRANT … ON DATABASE`) are lost.

Other services keep running and see errors meanwhile; the dialog recommends
stopping them. Zefir does not stop them itself, since it does not know which ones
use the database.

### Roles

| Action | Scope |
|---|---|
| See policies, backups and destinations (no secrets) | `read` |
| Back up now | `deploy` |
| Policies, destinations, delete, forget, restore | `admin` |

### API

| Method | Path | Scope |
|---|---|---|
| `GET`, `POST` | `/backup-destinations` | `read`, `admin` |
| `PUT`, `DELETE` | `/backup-destinations/{id}` | `admin` |
| `GET`, `POST` | `/projects/{p}/services/{s}/backup-policies` | `read`, `admin` |
| `GET` | `/projects/{p}/services/{s}/backup-suggestion` | `read` |
| `PUT`, `DELETE` | `/backup-policies/{id}` | `admin` |
| `POST` | `/backup-policies/{id}/run` | `deploy` |
| `GET` | `/backups?project=&service=` | `read` |
| `GET` | `/backups/{id}` | `read` |
| `DELETE` | `/backups/{id}?forget=` | `admin` |
| `POST` | `/backups/{id}/restore` | `admin` |

`restore` takes `{"target": "project/service", "confirm": "project/service",
"safety_backup": true}`; `confirm` must equal `target`, so a script cannot
restore by accident either. Changes are audited (`backup.run`, `backup.restore`,
`backup_policy.create`, …) without credentials, and `/events` announces job
changes.

**CLI**: `zefir backups list|run|restore|delete`, `zefir backups policies`, and
`zefir backups destinations`; `restore` asks for the target's name unless
`--confirm` gives it, and the S3 secret is read from stdin or a prompt.

**Dashboard**: a Backups tab per service (policies, history, run, restore with
typed confirmation), a Backups page with every recent backup, and destinations
under Settings. English and Spanish.

**Alert**: `backup_failed`, a one-off warning with service, node and reason. It
covers failed, skipped and lost backups. A failed restore is `critical` under the
same kind.

### Storage in SQLite

- Control 0021: `backup_destinations`, `backup_policies` (cascade with the
  service), `backups` (no cascade; one running job per service and node).
- Control 0022: rebuild `alerts` with `backup_failed`.
- Agent 0009: `backup_jobs` (state, key and upload id; no credentials).

## Risks

- **A backup nobody restored is a guess.** Integration tests restore every
  engine and compare the data. The docs ask for a periodic trial restore into
  another service.
- **`cp.db` loss** loses the list of backups, not the objects. The docs give the
  manual restore command of each engine and repeat that `cp.db` and the master
  key need their own copy.
- **Load**: a dump reads the whole database. One job per node, and a suggested
  hour at night.
- **Custom images** without the tools: the first run fails naming the missing
  program.

## Tests

- Domain: schedules (UTC days, missed runs), retention, names, suggestions.
- Agent, with fakes: exit code, truncated output, empty dump, disk guard,
  redaction, repeated commands, crash recovery, exclusion with deployments.
- S3 adapter against an in-process HTTP server: retries, abort, no redirect, no
  URL in errors.
- API: role of every route, sealed secret never returned, confirmation, `409`s.
- Docker (`#[ignore]`, only `zefir-test-*` with `dev.zefir.test=true`): backup,
  change, restore and compare for each engine at its catalog version; a corrupt
  file and a broken archive; an S3 round trip against a local S3-compatible
  server, allowed over plain HTTP only by a constructor not reachable from
  configuration.

## Delivery

| Unit | Commit |
|---|---|
| 1 | `feat(domain): model database backups` (policies, schedule, retention, ports) |
| 2 | `feat(adapters): stream exec output and store backups` (exec, local store, S3) |
| 3 | `feat(agent): back up and restore databases` (engines, jobs, recovery) |
| 4 | `feat(proto): run backups on remote nodes` (commands, capability, outbox) |
| 5 | `feat(control): schedule, keep and restore backups` (migrations, API, alerts, audit) |
| 6 | `feat(cli): manage backups` |
| 7 | `feat(web): manage backups from the dashboard` |

Each unit carries its tests and docs; `docs/backups.md` starts in unit 3 and
`README.md` is updated in unit 7.

## Deviations

Unit 3:

- MySQL and MariaDB dumps use `--databases`, so the dump creates the database with
  its character set.
- A PostgreSQL, MySQL or MariaDB database that does not exist is restored without a
  safety backup: there is nothing to save.
- An agent reports its unfinished jobs again every hour, so 7 hours of silence mean
  that the job is lost.
- Stopping, restarting or removing a service by hand is still allowed during a job,
  and breaks it.
- The Docker test of the MySQL image uses a password without `"`: the image's own
  entrypoint cannot start with one.

Unit 5:

- Policies of one service that are due at the same time take turns instead of
  failing the second one. Only a run whose *own* previous backup is still running
  is skipped.
- A job the Control Plane gave up on still accepts its late result.
- A restore is sent once: if the node is offline it is refused and not recorded; if
  the answer is lost it is not sent again, so it can never start by surprise later.
- A policy whose engine contradicts the service's image is refused, and so is a
  restore into a service of another or an unknown engine (unless a policy names it).
- The endpoint and the bucket of a destination cannot change while backups are
  recorded there: their keys would point to another place, and deleting them would
  look like a success.
- Lowering `keep` deletes nothing until the next successful backup.
- Failed deletions are tried again every 15 minutes.

Unit 7:

- The backups of a service are a page linked next to its logs and metrics: the
  service page has no tabs.
- An extra Docker test (`crates/zefir-control/tests/backup_e2e.rs`) runs the whole
  path of an all-in-one server through the HTTP API.

## Verification

`cargo fmt`, `clippy` and `test` with the stable toolchain CI uses, the Docker
tests of this plan, the web checks, and the dashboard in a browser as each role.
A real cloud bucket and a real remote node are not available here and will be
reported as not verified.
