# CLI

`zefir` is the command-line client of the Control Plane: it lists, deploys, rolls
back, starts and stops services, streams logs, manages secrets, registry credentials and the nodes of
the fleet, and shows health, metrics, alerts and Priority Shedding. It is a token client of the
[HTTP API](api.md): everything it does, a script can do with `curl`. The
exception is `zefir install`, which [installs Zefir](installation.md) on the
server it runs on.

## Quick path

1. Build it and create a token on the server (or in the dashboard, Settings → API
   tokens):

   ```bash
   cargo build --release -p zefir-cli          # ./target/release/zefir
   zefir-control token create --name laptop --scope deploy
   ```

2. Save the server and token in a profile. `login` checks the token with
   `GET /api/v1/auth/session` before writing anything; it prompts for the token
   (no echo) or reads it from standard input:

   ```bash
   zefir login --url https://zefir.example.com
   ```

3. Work:

   ```bash
   zefir ps                                     # every service, state and health
   zefir deploy shop/api --image ghcr.io/acme/api:1.5.0 --follow
   zefir logs -f shop/api
   ```

Services are always addressed as `<project>/<service>`. Every command has `--help`.

## Commands

| Command | What it does | Scope |
|---|---|---|
| `login`, `logout`, `whoami` | Save / forget a profile's token; show who the token is | `read` (`login`, `whoami`) |
| `config path\|show\|use <p>\|remove <p>` | Inspect profiles (tokens masked), set the default, delete one | — (local) |
| `projects` (= `projects list`) | List projects with their display name | `read` |
| `projects rename P "Display Name" \| --clear` | Set (or remove) the label shown for a project; the project name never changes | `admin` |
| `ps [PROJECT]` (= `services list`) | Services with their project's display name, state (`running`, `stopped`, `shed`), health, tier, image, port, domains | `read` |
| `services show P/S` | A service's configuration (env and secret **names** only, volumes in `source:target[:ro]` form), placement, health and each node's instance | `read` |
| `start\|stop\|restart P/S [--node N]` | Lifecycle actions, on every node of the service or on one | `deploy` |
| `deploy P/S [-i IMAGE] [--target T]… [-f]` | Deploy an image; without `--image`, redeploy the configured one | `deploy` |
| `deploy P/S --from-git [--commit SHA] [--no-deploy] [-f]` | Build the service's [GitHub source](github.md) on the server (the branch's latest commit, or `SHA`) and deploy it; `-f` streams the build log, then follows the rollout | `deploy` |
| `builds list [P/S] [--limit N]` | Recent builds (all services, or one): status, commit, message, author, trigger | `read` |
| `builds show ID` | A build: commit, branch, image and image id, rollout, error, duration | `read` |
| `builds logs ID` | A build's log (secret values already `***`); a running build's is followed until it ends, and a failed build exits with status 1 | `read` |
| `rollback P/S [--release ID] [--target T]… [-f]` | Roll back to the previous release, or to `ID` | `deploy` |
| `deployments list [P/S] [--limit N]` | Recent deployments (all services, or one) | `read` |
| `deployments show ID` | A deployment and its progress events | `read` |
| `rollouts show ID` | A rollout and the deployment on each of its nodes | `read` |
| `releases P/S` | Rollback targets, newest first | `read` |
| `logs P/S [-f] [-n N] [--since 10m] [-t] [--node N]` | Container output; `stdout` lines go to stdout, `stderr` lines to stderr | `read` |
| `secrets list SCOPE` | Secret keys of `project` or `project/service` | `read` |
| `secrets set SCOPE KEY [--stdin]` | Set a secret (value from stdin or a prompt) | `admin` |
| `secrets unset SCOPE KEY` | Delete a secret | `admin` |
| `registries list` | Registry credentials (host, username; never the password) | `admin` |
| `registries add HOST --username USER [--password-stdin]` | Add or replace a registry credential (password from stdin or a prompt) | `admin` |
| `registries remove HOST` | Delete a registry credential | `admin` |
| `backups list [P\|P/S] [-n N]` | Backups and restores, newest first | `read` |
| `backups run P/S [--policy ID] [-f]` | Back up now; `-f` waits and exits with status 1 if it fails | `deploy` |
| `backups restore ID [--into P/S] [--confirm P/S] [--no-safety-backup] [-f]` | Replace a database with a backup, after typing the service's name | `admin` |
| `backups delete ID [--forget]` | Delete a backup and its file (`--forget`: only the record) | `admin` |
| `backups policies list P/S`, `backups policies add P/S [flags]`, `backups policies remove ID` | What is backed up, where and when | `read` / `admin` |
| `backups destinations list`, `backups destinations add NAME [flags]`, `backups destinations remove NAME` | S3-compatible buckets (the secret key from stdin or a prompt) | `read` / `admin` |
| `catalog list [--category C] [--search TEXT]` | One-click templates of the [service catalog](catalog.md) | `admin` |
| `catalog show ID` | A template's services, images, inputs and notes | `admin` |
| `catalog deploy ID PROJECT [--domain D] [--name N] [--node NODE] [-i KEY=VALUE]… [--follow]` | Create a new project from a template and deploy it in dependency order; prints the generated secrets **once** | `admin` |
| `compose preview FILE [--project P] [flags]` | What a [Docker Compose file](compose.md) would become; exits with status 1 if it cannot be imported | `admin` |
| `compose import FILE PROJECT [--yes] [--follow] [flags]` | Show the preview, ask, create the new project and deploy it in order | `admin` |
| `health [P/S] [--node N]` | Health of every service a node monitors, or one service | `read` |
| `metrics [P/S] [--since 1h] [--resolution raw\|1m] [--node N]` | Last / min / avg / max of each host (or service) metric over a range | `read` |
| `alerts list [--open] [--limit N]` | Alert history, newest first | `read` |
| `shedding [--node N] status\|pause\|resume\|release-all` | Priority Shedding status and controls of a node | `read` / `admin` |
| `nodes list` | Every node (revoked ones included): status, connected, heartbeat, tags, agent version, last seen, certificate expiry | `read` |
| `nodes show N` | A node and the services placed on it | `read` |
| `nodes token create [--name N] [--tag T]… [--ttl 15m]` | A one-time enrollment token and the agent's install command (shown once) | `admin` |
| `nodes token list`, `nodes token delete ID` | Enrollment tokens (never their value); delete an unused one | `admin` |
| `nodes tags set N TAG… \| --clear` | Replace (or clear) a node's tags; services placed by tag follow at once | `admin` |
| `nodes revoke N` | Revoke a remote node for good (its certificates are refused) | `admin` |
| `events [--metrics]` | Live events (health changes, alerts, shedding…), one line each | `read` |
| `install [--mode M] [flags] [--yes] [--dry-run]` | Install Zefir on this server (all-in-one or agent), interactively on a terminal; see [installation](installation.md) | — (local, root) |
| `migrate rollback [--backup DIR] [--data-dir DIR] [--yes]` | Undo a migration from Docker + nginx; see [migration](migration.md) | — (local, root) |
| `migrate finalize [--backup DIR] [--data-dir DIR] [--yes]` | Remove the old containers of the migrated services (never their volumes) | — (local, root) |
| `update status` | Running and latest versions, release notes link, settings, the last update and every node's agent | `read` |
| `update check` | Ask GitHub for the latest release now | `admin` |
| `update apply [--yes]` | Apply the latest release (or update the agents that lag); asks for confirmation | `admin` |
| `update settings [--mode automatic\|notify\|off] [--window HH:MM-HH:MM]` | Show or change the update mode and the daily maintenance window (UTC) | `read` / `admin` |
| `update apply-staged` | The privileged updater, run by `zefir-updater.service`; see [updates](updates.md) | — (local, root) |

## Installing a server

`zefir install` is the one command that talks to the local host instead of
the API: run as root, it checks the server, writes the configuration, starts
`zefir-control` (all-in-one) or enrolls and starts `zefir-agent`, and lists
the Docker + nginx workloads it could migrate. All-in-one, it needs a
domain (`--domain`, checked in DNS; or `--no-domain`), publishes the
dashboard on `https://<domain>/`, waits for the Control Plane and its
certificate, and prints the dashboard's address and the setup token. On a
terminal it is a full-screen installer (ratatui) that prints the equivalent
command at the end; with flags and `--yes` it runs unattended; `--dry-run`
only prints. The
enrollment token comes from `ZEFIR_ENROLL_TOKEN` (or `--token` typed on the
command line, never from `ZEFIR_TOKEN`). See [installation](installation.md).

```bash
sudo zefir install                                   # interactive
sudo zefir install --mode all-in-one --domain cp.example.com --dry-run
```

`zefir migrate rollback` and `zefir migrate finalize` also run on the host
(as root): they read the latest backup under `/var/lib/zefir/migration/`
(`--backup` picks another, `--data-dir` another data directory), print what
they will do and ask for confirmation (`--yes` without a terminal). See
[migration](migration.md).

## Deploying from a script

A deploy or rollback is a [rollout](deployments.md#triggering-a-deployment): one
deployment on every node the service's placement selects. `--follow` (`-f`)
waits until the whole rollout finished on every node, printing each node's
progress events (UTC times, prefixed with the node when there are several) and
each deployment's outcome, and sets the exit status:

| Outcome | Exit status |
|---|---|
| `succeeded` (every node) | `0` |
| `partial` or `failed` (including a deployment that was rolled back, or a node that was offline) | `1`, naming each failed node and its error |
| `--timeout 10m` elapsed | `1`; the rollout keeps running on the server |

`--poll-interval` (default `1s`) sets how often the rollout is polled.
Stopping the CLI (Ctrl-C) never cancels a deployment. Without `--follow`, a
rollout on several nodes is printed as one line per node; follow it later with
`zefir rollouts show ID`.

```bash
ZEFIR_URL=https://zefir.example.com ZEFIR_TOKEN=$ZEFIR_TOKEN \
  zefir deploy shop/api --image "ghcr.io/acme/api:$GITHUB_SHA" --follow --timeout 15m
```

For CI, the [signed webhook](deployments.md#ci-github-actions) avoids storing an API
token in the pipeline.

## Several nodes

On a fleet ([multi-server](multi-server.md)), commands that act on a service go
to the nodes its placement selects, and node-level commands to the **default
node** (the Control Plane's own node, otherwise the only node). `--node NAME`
picks one node instead:

| Command | Without `--node` | With `--node edge-1` |
|---|---|---|
| `start`, `stop`, `restart` | Every node of the service | That node only (the server refuses a `stop`/`start` that would change the running intent shared by several nodes) |
| `logs` | Every node's output, merged; each line is prefixed with `[node]` when the fleet has more than one node | That node's output, unprefixed |
| `health P/S`, `metrics P/S` | The only node the service runs on | The service on that node |
| `health`, `metrics` | The default node | That node (`/nodes/edge-1/…`) |
| `shedding …` | The default node's shedder | That node's (`--node` goes before or after the action) |

When the server needs a node and none was given, its message is shown as is,
with a hint:

```text
error: 400 Bad Request: service `api` runs on 2 nodes (edge-1, edge-2): specify a node
hint: pass --node <name> (see `zefir nodes list`)
```

`deploy` and `rollback` take `--target` to narrow the rollout to some of the
service's nodes: `--target node=edge-1` (repeat for several nodes) keeps the
named nodes, `--target tag=eu` (repeat for several tags) the nodes carrying all
the tags; both kinds together keep the nodes matching both. Targets never add a
node the placement does not select (`409` when they select none):

```bash
zefir deploy shop/api -i ghcr.io/acme/api:1.6.0 --target node=edge-1 --follow
zefir rollback shop/api --target tag=eu
```

`zefir nodes token create --name edge-2 --tag eu` prints a one-time token and
the install command to run on the new node (see
[enrollment](multi-server.md#enrollment)); `zefir nodes list` then shows it
`online` once its agent connects.

## Secrets

Values are write-only. The CLI never prints one and never accepts one as an
argument (it would end up in the shell history and the process list): `secrets set`
reads standard input when it is not a terminal (or with `--stdin`), dropping one
trailing newline, and otherwise prompts without echo.

```bash
zefir secrets set shop/api DATABASE_URL            # prompts
printf %s "$DB_URL" | zefir secrets set shop DATABASE_URL
```

New values take effect at the next deployment.

## Private registries

Images in private registries need a credential
([deployments](deployments.md#private-registries)). Like secret values, the
password is never an argument: `registries add` reads standard input when it is
not a terminal (or with `--password-stdin`), dropping one trailing newline, and
otherwise prompts without echo.

```bash
zefir registries add ghcr.io --username acme-bot                   # prompts
printf %s "$GHCR_TOKEN" | zefir registries add ghcr.io -u acme-bot --password-stdin
zefir registries list
zefir registries remove ghcr.io
```

The host is normalized (`https://index.docker.io/v1/` → `docker.io`); one
credential per host, used by every project from the next deployment.

## Backups

See [backups](backups.md) for what a backup holds and what a restore does.

```bash
# A bucket, so that copies survive the server (prompts for the secret key).
zefir backups destinations add offsite --endpoint https://s3.eu-central-1.amazonaws.com \
  --region eu-central-1 --bucket my-backups --access-key-id AKIA…

# Engine, database, user and secret are taken from the service when not given.
zefir backups policies add shop/db --destination offsite --schedule "daily 03:00" --keep 14
zefir backups run shop/db --follow

zefir backups list shop/db
zefir backups restore <backup id> --into shop/db-copy --follow
```

`restore` says what it is about to replace and asks for the name of the target
service. In scripts, repeat it with `--confirm shop/db-copy`; without a terminal and
without `--confirm` nothing is restored. Schedules are in UTC.

## Catalog

The [service catalog](catalog.md) deploys databases and popular apps as new
projects:

```bash
zefir catalog list --category database
zefir catalog show wordpress
zefir catalog deploy postgresql pg                       # internal database
zefir catalog deploy wordpress blog --domain blog.example.com --follow
zefir catalog deploy pgadmin pga -d pga.example.com -i admin_email=ops@example.com
```

`catalog deploy` prints the generated passwords and keys **once** (they are
never shown again: save the ones you need) and, for databases, the connection
URL with `<password>` in place of the password plus the project secret holding
the full URL (for example `DB_URL`). With `--follow` it waits until every
service is deployed, printing each status change, and fails when a deployment
fails (the services depending on it are not deployed). `--json` prints the raw
instantiation response, secrets included.

## Compose

[Import a Docker Compose file](compose.md) as a new project:

```bash
zefir compose preview compose.yml                # what it would become; creates nothing
zefir compose import compose.yml shop --domain web=shop.example --follow
```

`import` shows the preview and asks before it creates anything; `--yes` skips the
question, never a problem of the file. If there is one, both commands print it with
its line and exit with status 1. Decisions about the file, all repeatable except
`--node`:

| Flag | What it decides |
|---|---|
| `--domain web=shop.example` | A domain of a service |
| `--port web=3000` | The port it listens on, if the file names several or none |
| `--probe-port db=5432` | The port that tells whether it is ready; `0` for none |
| `--secret web/LICENSE`, `--plain web/PUBLIC_KEY` | Store a variable sealed, or in plain text although it looks like a credential |
| `--empty-volume ./uploads` | Start this relative path as an empty volume |
| `--allow-host-path /srv/media` | Let the services use this path of the server |
| `--with-profile workers` | Import the services of a profile of the file too (`--profile` chooses the server) |
| `--node edge-1` | Place every service on this node |

`.env` and the env files the Compose file names are read from **its directory** and
listed. One outside of it, also through a symlink, is not read, because a downloaded
file could name `~/.aws/credentials`: give it with `--env-file NAME=PATH`, where `NAME`
is the path as the Compose file writes it. `--json` prints the server's answers.

## Builds from GitHub

Services whose [source](github.md) is a GitHub repository are built on the
server on every push. From a terminal:

```bash
zefir deploy shop/web --from-git --follow          # build the branch's head, then deploy
zefir deploy shop/web --from-git --commit 4f2a9c1  # rebuild and redeploy an older commit
zefir deploy shop/web --from-git --no-deploy       # build only
zefir builds list shop/web
zefir builds logs <build-id>
zefir rollback shop/web                            # the previous build's image, no rebuild
```

`--from-git` cannot be combined with `--image`. With `--follow` the build's
log is streamed until it ends, then the rollout that deploys the image is
followed like `deploy --follow`; the command exits with status 1 when the
build or a deployment fails (or the deployment could not be queued: another
one is running, the service is shed). `services show` prints the source and
the last build.

## Updates

Zefir [updates itself](updates.md) from GitHub releases:

```bash
zefir update status                      # versions, settings, last update, agents
zefir update check                       # ask GitHub now
zefir update apply                       # apply the latest release (asks first; --yes in scripts)
zefir update settings --mode automatic --window 02:00-04:00   # inside the window, UTC
```

`apply` updates the Control Plane's host, then the nodes follow one at a
time; your containers keep running. With an up-to-date Control Plane it
updates the agents that lag (nodes that were offline).

## Configuration and profiles

Profiles live in `$XDG_CONFIG_HOME/zefir/config.toml` (default
`~/.config/zefir/config.toml`), written with mode `0600` in a `0700` directory:

```toml
default_profile = "prod"

[profiles.prod]
url = "https://zefir.example.com"
token = "zft_…"

[profiles.staging]
url = "https://zefir.staging.example.com"
token = "zft_…"
```

Every setting can be overridden per command; flags win over environment variables,
which win over the file:

| Flag | Environment | Meaning |
|---|---|---|
| `--config PATH` | `ZEFIR_CLI_CONFIG` | Configuration file |
| `--profile NAME` | `ZEFIR_PROFILE` | Profile [default: `default_profile`, else `default`] |
| `--url URL` | `ZEFIR_URL` | Control Plane URL (without `/api/v1`) |
| `--token TOKEN` | `ZEFIR_TOKEN` | API token |
| `--json` | — | Raw JSON output |

With both `ZEFIR_URL` and `ZEFIR_TOKEN` set, no configuration file is needed (CI).
The first profile saved by `login` becomes the default; `zefir config use NAME`
changes it. `logout` only forgets the token locally: revoke it in the dashboard if
it leaked.

## Output

Tables are aligned for reading; times are relative (`3m ago`) except progress and
log timestamps, which are UTC. `--json` prints the API's raw response instead (see
[api.md](api.md) for the shapes), with these exceptions:

| Command | `--json` output |
|---|---|
| `ps` / `services list` | The services of every listed project, each with an added `project` field |
| `deployments show` | `{"deployment": …, "events": […]}` |
| `deploy -f` / `rollback -f` | Only the final rollout (`GET /rollouts/{id}`); the final deployment from a server without rollouts |
| `logs`, `events` | One JSON object per line (`log` data; `{"event", "data"}`) |
| `start`, `stop`, `restart`, `secrets unset`, `registries remove`, `logout`, `config use\|remove` | Nothing (the API answers `204`) |

## Errors

Every failure prints `error: …` on stderr and exits with status `1` (`2` for
invalid arguments). API errors show the status and the server's message, with a
hint for the common ones:

```text
error: 409 Conflict: a deployment is already running for this service
error: 403 Forbidden: insufficient scope: admin required
hint: the token lacks the required scope (read < deploy < admin): …
```

`503` from `health`, `metrics`, `alerts` or `shedding` means no agent is attached,
the node is offline, or monitoring is disabled; `ps` and `services show` then
show health as `-`. On a fleet without a default node, `ps` shows health as `-`
too (it has no single node to ask); `services show` of a service on several
nodes shows each node's state and health instead of one health.
