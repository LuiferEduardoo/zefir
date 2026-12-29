# Database backups

Zefir dumps the databases of your services with the engine's own tools, keeps the
dumps on the node or in an S3-compatible bucket, and restores them.

Supported engines: **PostgreSQL, MySQL, MariaDB and MongoDB**. Volumes, Redis and
ClickHouse are not backed up, and neither is Zefir's own `cp.db`: copy it and the
master key yourself, somewhere else.

> **A backup you never restored is a guess.** Restore one into another service
> from time to time and look at the data.

## Setting it up

1. For copies that survive the server, add an S3-compatible **destination** (`https`
   only): endpoint, region, bucket and an access key that can read, write and delete
   objects in that bucket and nothing else. Its secret is stored sealed.
2. Add a **policy** to the service: engine, database, user, the secret that holds the
   password, destination, schedule and how many to keep. Zefir suggests values from
   the image and its variables; check them. MySQL and MariaDB need `root`: other
   users cannot dump routines.
3. Run it once, and restore the result into another service.

Commands: [`zefir backups`](cli.md#backups). The endpoints are in the
[API reference](api.md#backups). Viewers see policies and
backups, operators can also back up now, and only administrators configure, restore
and delete.

## What is saved

One policy saves one database of one service (for MongoDB, one database or all of
them except `admin`, `config` and `local`). **Only that database**: roles, users and
other databases of the same server are not in it.

| Engine | How | Consistency |
|---|---|---|
| PostgreSQL | `pg_dump --format=custom` | a snapshot of one moment |
| MySQL | `mysqldump --single-transaction --routines --triggers --events …` | a snapshot of one moment for InnoDB tables only |
| MariaDB | `mariadb-dump` (or `mysqldump`), the same | InnoDB tables only |
| MongoDB | `mongodump --archive` | **not** one moment while the application writes |

The tools run inside the service's own running container (`docker exec`), so their
version always matches the server's. A stopped or shed service cannot be backed up,
and an image without the tools fails naming the missing program.

The password is the one of a [secret](security.md) the service already receives.
It travels in the environment of the `docker exec`: no command line, Docker event or
error message ever shows it.

A backup only counts when the program ended with exit code 0, its output arrived
whole and is not empty, and, for MySQL and MariaDB, it ends with the
`Dump completed` line. A MongoDB database without collections is an error, because
that is how a misspelt name looks.

## Where dumps are kept

Dumps are compressed with gzip and identified by their size and SHA-256. Their name
says what they are, also without Zefir:

```
<prefix>/<project>/<service>/<database>/<UTC time>-<backup id>.<pgdump|sql|archive>.gz
```

- **On the node**: `<data_dir>/backups/` (`/var/lib/zefir/backups`), directories
  `0700` and files `0600`. A backup is refused with less than 1 GiB free, or less
  than twice the size of the previous one, and stopped if free space falls below
  512 MiB. It does **not** survive the loss of the server.
- **In a bucket**: multipart uploads, invisible until the dump is known to be good.
  The largest compressed dump is 156 GiB. Add a lifecycle rule to the bucket that
  aborts incomplete multipart uploads: Zefir aborts its own, but it cannot if the
  node dies for good.

**Dumps are not encrypted by Zefir.** Whoever can read the bucket, or is root on the
node, reads the data. A key that only lived on the lost server would make the
backups useless.

## Schedule and retention

A schedule is `manual`, `daily HH:MM` or `weekly <day> HH:MM`, in **UTC**.

- A run missed while the Control Plane was down happens once, when it is back.
- If the node is offline the backup waits for an hour and then fails.
- Policies of one service that are due together run one after the other. If the
  previous backup of the *same* policy is still running, the new one is skipped.
- A service on several nodes holds independent databases: each run makes one backup
  per node.

`keep` counts the **successful scheduled** backups of a policy on each node. The
older ones are deleted only when a new one succeeds, so the last good backup is
never lost to retention, however many runs fail, and lowering `keep` deletes nothing
by itself. Manual and safety backups stay until an administrator deletes them, and so
do all the backups of a deleted policy, service or project.

A file that cannot be deleted (node offline, access denied) is tried again every
15 minutes and the reason is shown. *Forget* removes only the record: it is the
only option for a file on a server you no longer have. A destination cannot be
deleted, nor pointed at another endpoint or bucket, while recorded backups are in it.

**Alerts**: `backup_failed` when a backup fails, is skipped or is lost (no news of it
for 7 hours); critical when it is a restore. See [monitoring](monitoring.md).

## Jobs

A node runs one backup or restore at a time, in order; one ends after 6 hours at
most. While a service has one running:

- a deployment of it fails and says so; a job waits for a running deployment;
- Priority Shedding and the automatic restarts leave it alone;
- stopping, restarting or removing it by hand still works, and breaks the job.

If the agent restarts, its unfinished jobs fail. Partial files are removed at once,
the temporary databases of a restore as soon as their container answers, and an
unfinished upload by the next job for the same bucket (the node never stores the
bucket's credentials).

## Restoring

A backup can be restored into its own service or into another one of the same engine,
also when its service no longer exists. The user and password are those of the
target: from its backup policy, else from its image's variables. The database keeps
the name it has in the backup. A backup on a node's disk can only be restored on that
node. A restore is never repeated by itself: if its node is offline it is refused.

Before anything about the database changes, the dump is downloaded if needed (to
`<data_dir>/backups/.restore`, so the node needs room for it) and its size, SHA-256
and compression are checked. Then a **safety backup** of the current contents is made
in the same destination, unless you declined it. **If it fails, nothing is restored.**
If the database does not exist there is nothing to save, and it is created.

| Engine | How | If it fails halfway |
|---|---|---|
| PostgreSQL | Into a new database, in one transaction. Then its connections are closed, the names are swapped in one transaction and the old one is dropped | The live database is untouched |
| MySQL, MariaDB | The database is dropped and created again from the dump | **The database is left incomplete.** The error names the safety backup: restore it |
| MongoDB | `mongorestore --drop` replaces every collection of the backup | Some collections may be replaced and others not |

- PostgreSQL, MySQL and MariaDB end exactly as they were. MongoDB keeps collections
  created after the backup.
- PostgreSQL needs room for a second copy of the database. Settings and grants on the
  database itself (`ALTER DATABASE … SET`, `GRANT … ON DATABASE`) are lost. Objects
  keep their owners, so every role that owns something must exist: when you restore
  into another service, give it the same `POSTGRES_USER` or create the roles first.
- Other services see errors during a restore. **Stop the ones that use the database**
  first; Zefir does not know which they are.

## Restoring without Zefir

Everything a dump needs is in its file. With the container of the database running
(`$C`), and the password of its administrator at hand:

```bash
# PostgreSQL: into a new, empty database
docker exec "$C" createdb -U app restored
gunzip -c backup.pgdump.gz | docker exec -i "$C" pg_restore -U app -d restored --single-transaction --exit-on-error

# MySQL and MariaDB (`mariadb` instead of `mysql`): replaces the database it names
gunzip -c backup.sql.gz | docker exec -i "$C" sh -c 'MYSQL_PWD="$MYSQL_ROOT_PASSWORD" mysql -u root --binary-mode'

# MongoDB: replaces the collections it contains
gunzip -c backup.archive.gz | docker exec -i "$C" sh -c 'mongorestore --archive --drop -u "$MONGO_INITDB_ROOT_USERNAME" -p "$MONGO_INITDB_ROOT_PASSWORD" --authenticationDatabase admin'
```
