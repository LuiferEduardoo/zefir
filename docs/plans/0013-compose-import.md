# 0013 — Docker Compose import

**Status: IMPLEMENTED (2026-12-28, units 1 to 6). APPROVED (2026-12-28) by the owner, scope and design, including host paths confirmed one by one and the coverage of the first version (see [Decided by the owner](#decided-by-the-owner)). Last of four plans: user roles (0010), database backups (0011), path routing (0012), Docker Compose import. Stacked on 0012 (`feat/path-routing`).**

## Context

Most self-hosted applications publish a Compose file. Today each service must be
typed again by hand. What exists (read on 2026-12-28, commit `5417707`):

- **Creating several services**: `app/templates.rs` creates a project, its
  services and secrets, deletes the project if a step fails, and deploys level by
  level in the background (`deploy_levels`, `wait_rollout`). The levels are
  generic; the creation is tied to `ServiceTemplate`.
- **Service model**: image, command, variables, secrets, volumes, one HTTP port,
  HTTP or TCP probe, stop grace, strategy. No entrypoint, user, health command,
  limits, labels or restart policy (always `unless-stopped`). No file contents.
- **Names**: projects and services are slugs of at most 20 characters, without `_`.
- **DNS**: every service container joins `zefir-p-<project>` with exactly one
  alias, the service name (`agent/src/spec.rs`). So `db` in a connection string
  works, **if** the service is really called `db` and runs on the same node.
- **Readiness**: a candidate that exits fails its deployment at once. Compose would
  restart it until its database answers.
- **Bind mounts**: `BindPolicy` already refuses the Docker socket, `/`, `/proc`,
  Docker's and Zefir's directories, and writable system directories, in the domain
  and again on the node after resolving symlinks. Zefir never creates a host path.
- **Secrets**: `looks_like_secret` (used by `zefir migrate`) judges names and values.
  The API never returns the value of any variable, but it does return `command` to
  every reader. `ValidationError` prints the offending value.
- **Roles**: creating a project, a service or a template needs `admin`. The audit
  log never stores bodies.

### Compose, checked

The table below follows the [Compose Specification at `2109aa2`](https://github.com/compose-spec/compose-spec/tree/2109aa20513b6aa60c40c994b7b1496911734187)
(2026-12-14). Behaviour the text leaves open was tried with `docker compose config`
5.1.3:

- Unquoted values are read as YAML types: `0755` becomes `493`, `1.10` becomes `1.1`,
  `1e3` becomes `1000`. `yes` and `on` stay text.
- Duplicate keys, dependency cycles and undeclared volumes are errors.
- `${VAR:+text}` works although the interpolation page does not list it.
- `.env` feeds interpolation only; a service gets it only through `env_file`.

### How many real files would work

26 files published by their projects or by `docker/awesome-compose` were classified
with a throwaway script and the rules of this plan (services behind a profile left
out). A small, hand-picked sample: an estimate, not a measurement.

| Outcome | Files |
|---|---|
| Accepted as published | 8 (31 %): Docmost, Gitea, Mealie, Miniflux, Nextcloud, Twenty, Umami, WordPress |
| Also accepted by turning `./data`-like directories into volumes in the preview | 3 more, 11 in all (42 %): Linkwarden, Paperless, Uptime Kuma |
| Refused until the file is edited | 15 (58 %) |

"Accepted" means that the preview has no blocker, not that the application was
deployed; Mealie's file names a local image (`mealie:dev`) that cannot be pulled.
Reasons in the refused files, often several per file: a configuration file or script
next to the Compose file (7), `entrypoint` (5), the Docker socket (3), `user` (3), a
secret in `command` (2), one-shot jobs (2), `build` without an image (2), a
name that is not a slug (3).

**Trade-off.** More than half of the files need an edit. Refusing is still right: the
alternative is an application that starts without its configuration, or as another
user, with nobody told. The text stays editable next to the errors, so deleting a line
*is* the way to accept losing it. Supporting `entrypoint` and `user` together would
alone unblock only one of these files (Outline); configuration files matter most and
need their own plan.

## Scope

In scope: paste or upload one Compose file with its env files; preview; create a
**new** project; API, CLI and dashboard; docs and tests.

Out of scope:

- `build:`, and applying a file to an existing project.
- New service fields (entrypoint, user, health command, limits, file contents, extra
  DNS names). They touch the database, the protocol and old agents.
- `include`, `extends`, override files, several documents, one-shot jobs.
- Generating passwords, exporting to Compose, and adopting running containers or
  their data (`zefir migrate` does that).

## Behaviour

Every finding names the service, the key and the line, and is one of:

- **Blocker**: the project cannot be created. Used when dropping the key could change
  data, security, or whether the service works.
- **Warning**: the key is left out, and the preview says what that means.
- **Note**: how something was translated.

A key that is not in the table is a blocker. `x-*` extensions are the only thing
skipped without a finding, as the specification says.

### Top level

| Key | Result | Reason |
|---|---|---|
| `services` | Translated | |
| `name` | Translated | Suggests the project name, as a slug |
| `volumes` | Translated | See [Volumes](#volumes). `driver` other than `local`, `driver_opts`, `external: true` and `name` refused; `labels` warning |
| `networks` | Warning | One network per project: services the file separates will reach each other. `internal: true` on **every** network in use becomes the project's no-egress option; on only some, refused, since it would open them. `external: true`, `ipam`, `driver_opts` and drivers other than `bridge` refused; `name`, `labels`, `attachable`, `enable_ipv4`, `enable_ipv6` warning |
| `version` | Note | Obsolete in the specification |
| `secrets`, `configs` | Refused | Files Zefir cannot mount |
| `include`, `models`, `jobs` | Refused | Other files, AI models, one-shot containers |

### Services

| Key | Result | Reason |
|---|---|---|
| `image` | Accepted | Required |
| `command` | Accepted | Text is split like a shell would, without running one. Empty (`[]`, `""`) refused: Zefir cannot clear an image's command |
| `environment`, `env_file` | Translated | See [Variables](#variables) |
| `depends_on` | Translated | See [Order](#order-and-readiness) |
| `ports`, `expose` | Translated, warning | **Nothing is published on the host.** The container side of TCP ports is offered as the port for a domain and a probe. UDP and other TCP protocols cannot be reached from outside |
| `volumes` | Translated | See [Volumes](#volumes) |
| `stop_grace_period` | Translated | Whole seconds, rounded up; above 600 refused |
| `restart` | Translated | Always `unless-stopped`; warning for `no`, `on-failure` or absent |
| `profiles` | Translated | The service is skipped, and shown as such, unless its profile is chosen |
| `networks` | Warning | As above. `aliases`: see [Names](#names). Fixed addresses, `mac_address`, `link_local_ips`, `driver_opts` refused; other options warning |
| `container_name`, `hostname`, `domainname`, `links` | Warning or refused | See [Names](#names) |
| `healthcheck` | Warning | Zefir probes TCP or HTTP; it runs no command inside |
| `build` | Refused; warning with `image` | The image is pulled, not built |
| `deploy`, `scale` | Mixed | `replicas`/`scale` above 1, `mode` other than `replicated`, `placement` and reserved devices refused; `resources`, `update_config`, `rollback_config`, `restart_policy`, `endpoint_mode`, `labels` warning |
| `cpus`, `cpu_count`, `cpu_percent`, `cpu_shares`, `cpu_period`, `cpu_quota`, `cpu_rt_runtime`, `cpu_rt_period`, `cpuset`, `mem_limit`, `mem_reservation`, `mem_swappiness`, `memswap_limit`, `pids_limit`, `blkio_config`, `oom_kill_disable`, `oom_score_adj`, `shm_size`, `ulimits` | Warning | Limits and tuning are not applied |
| `labels`, `label_file`, `annotations`, `logging`, `attach`, `develop`, `init`, `tty`, `stdin_open`, `tmpfs`, `platform`, `pull_policy`, `pull_refresh_after` | Warning | No effect in Zefir. For `traefik.*` labels the preview suggests a domain. `pull_policy: build` or `never` refused |
| `entrypoint`, `user`, `working_dir`, `group_add`, `umask`, `stop_signal` | Refused | The process would run differently, perhaps as root |
| `privileged`, `cap_add`, `devices`, `device_cgroup_rules`, `gpus`, `use_api_socket`, `credential_spec`, `runtime`, `isolation`, `sysctls`, `storage_opt`, `cgroup`, `cgroup_parent`, `ipc`, `pid`, `uts`, `userns_mode` | Refused | Access to the host, or special hardware |
| `cap_drop`, `security_opt`, `read_only` | Refused | Protection the file asks for would be lost |
| `network_mode`, `extra_hosts`, `dns`, `dns_opt`, `dns_search`, `mac_address` | Refused | Zefir owns the network; names would resolve differently |
| `secrets`, `configs`, `volumes_from`, `models`, `provider`, `extends`, `external_links` | Refused | Not available. For `secrets`: use the variable instead of its `_FILE` form |
| `post_start`, `pre_start`, `pre_stop` | Refused | No hooks |

### Variables

**Interpolation** follows the specification: `$VAR`, `${VAR}`, `:-`, `-`, `:?`, `?`,
nested defaults, `$$`, and also `:+` and `+`. It applies to values, never to keys, and
only to keys Zefir uses, so a missing variable in a `healthcheck` blocks nothing.

- Variables come only from the `.env` text the user supplies, plus
  `COMPOSE_PROJECT_NAME`. The server's own environment is never read.
- **Stricter than Compose**: an unset variable without a default is a blocker, not an
  empty string, since it is usually a forgotten password. Writing `VAR=` in `.env`
  states that it is empty.
- The message of `:?` is shown as written, without interpolating it.

**`env_file`**: the server opens no file. The preview lists the paths the file names
and the user pastes or uploads each one. A missing file is a blocker, unless
`required: false` (note). Later files win and `environment` wins over all. The
[format](https://github.com/compose-spec/compose-spec/blob/2109aa20513b6aa60c40c994b7b1496911734187/container_spec.md#env_file-format)
is implemented whole, with `format: raw`. A name without a value is taken from `.env`
or left out (note).

An unquoted value that Compose would rewrite (`0755`, `1.10`, `1e3`, a date) is a
blocker that asks for quotes: neither reading is safe to assume. Names that are not
`[A-Za-z_][A-Za-z0-9_]*`, such as Elasticsearch's `discovery.type`, are refused.

### Sensitive variables

A variable becomes a sealed service secret when any of these holds:

1. `looks_like_secret` says so for its name and final value;
2. its value was built from an interpolated variable that rule 1 calls a secret, so
   `DATABASE_URL: postgres://app:${DB_PASS}@db/app` is one whatever its name;
3. the user marks it.

The preview shows each variable with its class and the reason. The user can change it
both ways; making a detected secret plain shows what that means.

A variable that is a secret by 1 or 2 may be interpolated **only** into variables. In
any other key it is a blocker, because the rest of a service is readable by every user.
For `command` the message gives the fix: pass it as a variable and use
`sh -c 'exec server --password "$$PASSWORD"'`. A literal that looks like a credential in
`command` is a warning.

**Values never leave by accident:**

- The preview returns the value of plain variables only, so that interpolation can be
  checked, with `Cache-Control: no-store`. For secrets it returns the name and whether
  it is empty.
- Findings may name services, keys, variables, paths and domains, and give a line. They never
  quote the value of a variable, a command or a source line. A `ValidationError` is reduced to its kind, without value or reason.
- YAML errors keep their position only. The scanner's message can contain a character
  of the input.
- A body of the wrong JSON shape gets a fixed message, because serde's quotes the input.
- Input types have a redacted `Debug` and are wiped from memory on drop. Nothing is
  stored before the import; the audit log records `compose.preview` and
  `compose.import` without a body, as for every route.

### Names

A Compose service name that is not a Zefir slug (`plausible_db`,
`immich-machine-learning`) is a **blocker**, with a suggested slug and the lines that
mention the old one. Zefir does not rename it:

- other services would look for the old name, and it can be a default inside an image
  that appears nowhere in the file, as in Immich;
- replacing text is unsafe: in Plausible's
  `postgres://postgres:postgres@plausible_db:5432/plausible_db` the second one is the
  database, not the host.

Compose also resolves `container_name`, `hostname`, `links` aliases and network aliases;
Zefir does not. Dropping one is a warning, or a blocker if a variable or a command of the
import uses it as a host. `localhost` between services never worked in Compose either.

All services go to the **same node** (the default or the chosen one): project networks
do not span nodes. While a service is stopped, shed or not yet deployed its name does not
resolve, and its clients see a DNS error.

### Volumes

| In the file | Result |
|---|---|
| `data:/path` | Volume `<project>--<key>`, one name however many services share it. `--` cannot occur in a project name, so two projects never collide |
| `/srv/media:/path` | Bind mount, only if `BindPolicy` allows it **and** the user confirms that exact path |
| `/var/run/docker.sock` and everything `BindPolicy` denies | Refused for every role, with no way to confirm it: it would hand over the server |
| `./media:/path`, `~/media:/path` | Blocker: there is no directory on the server. The user may choose **an empty volume instead** (`<project>--<slug>-<short hash of the path>`, one per path), or edit it to an absolute path |
| `/path` (anonymous) | Refused: it needs a name, or its data could not be found again |
| `ro`, `rw`, `z`, `Z`, `nocopy` | `ro` accepted; `z`, `Z` and `nocopy` warning |
| `tmpfs` | Warning, as the `tmpfs` key |
| `image`, `npipe`, `cluster`, `subpath`, `propagation` | Refused |

- The choice for `./path` says that the volume starts **empty**: right for `./data`, wrong
  for `./nginx.conf`. A source or target that looks like a file, or a target under `/etc`,
  is not offered the choice.
- `external: true` and `name:` are refused because they would attach data from outside the
  project. An administrator can do it later by editing the service.
- Zefir reuses a volume that already exists and never deletes one. Importing under the name
  of a deleted project therefore finds its old data (and an old database password). The
  Control Plane cannot see a node's volumes, so the preview always lists the final names
  and says this.
- A service with a writable volume or bind mount gets `stop-first`; the others `blue-green`.

### Order and readiness

| `depends_on` | Result |
|---|---|
| List, or `service_started` | The dependency deploys first. Zefir also waits until it is ready |
| `service_healthy` | The same, with a warning if the dependency has no probe |
| `service_completed_successfully` | Refused: the dependency is a one-shot job. The message suggests a migration command |
| `required: false` | Ignored if that service is not imported |
| `restart: true` | Warning |
| A cycle, or an unknown service | Refused, as Compose does |

**Inferred order.** Without `depends_on`, the first deployment of an application would
fail while its database starts (Gitea and WordPress in the sample). If a variable names
another service as a host (`//db:`, `@db/`, `db:5432`, or the whole value of a variable
ending in `HOST`, `HOSTNAME`, `SERVER` or `ADDR`), that service deploys first; the preview
shows it as inferred. An inferred edge that closes a cycle is dropped. Matching any
occurrence is not enough: in WordPress the database's *user* is called `wordpress`.

**Probes.** A public service gets the TCP probe it has today. An internal one gets a TCP
probe on its only TCP port or, without one, on the usual port of a known database image
(`DatabaseEngine::of_image`, Redis, Valkey), unless its command runs something else than the
server: a scheduled dump with the PostgreSQL image listens on nothing. Otherwise there is none
and running for three checks is enough. The user can change or remove the port.

### Domains

In the preview the user can give any service `host` or `host/path` domains (plan 0012) and
choose the port, prefilled when there is only one candidate. A service with a domain becomes
public; the rest stay internal. Without any domain the preview says that nothing will be
reachable from outside.

## Design

### Where the code lives

- `zefir-domain::compose` (pure, like `migration`): a tree of nodes with lines, env files,
  interpolation that tracks secrets, and `plan(tree, choices) -> ComposePlan` with services,
  secrets, order and findings. The key tables above are data, so a test can compare them
  with the specification.
- `zefir-control::compose`: YAML to tree. `app/compose.rs`: preview and import.
- `app/stack.rs`, extracted from `templates.rs`: create a project from prepared services with
  their secrets, delete it on failure, deploy by levels. Both features use it.
- No migration, no protocol change and nothing new in the agent.

### YAML

**[`saphyr-parser`](https://crates.io/crates/saphyr-parser) 0.4.1**, which yields events, and
about 150 lines of ours to build the tree. State on 2026-12-28:

| Crate | Finding |
|---|---|
| `serde_yaml` | Deprecated by its author since 2024-03 |
| `serde_yml` | RUSTSEC-2025-0068 (its `libyml`: RUSTSEC-2025-0067) |
| `yaml-rust` | RUSTSEC-2024-0320, unmaintained |
| `serde_yaml_ng`, `serde_norway` | No release since 2024 |
| `serde-saphyr` 3.2 | Active, with budgets, duplicate and merge keys. A third major version this month, and it maps to Rust types: lines, tags and unquoted numbers need extra work |
| **`saphyr-parser` 0.4.1** | Active, no advisory, MIT or Apache-2.0, Rust 1.85, two small dependencies |

There is no `deny.toml` in the repository; the licence matches ours. The version is pinned to
0.4.1, out since 2026-11-25: 0.5.0 is two days old, too young to trust as a dependency, and what
it adds (a configurable depth and fixes to its own tree loader) is not used here. The project
breaks its API between minor versions, so only one module touches it.

Rules of our tree:

- An alias costs as many nodes as it copies, counted **before** copying.
- Duplicate keys, several documents, keys that are not text and tags outside the YAML core
  (`!reset`, `!override`) are errors with their line.
- `<<` accepts a mapping or a list of mappings; explicit keys win.
- Scalars keep their text and whether they were quoted. Only `true` and `false` are booleans.

A prototype read all 26 files (the largest, Dify, 2 988 nodes in 7 ms in a debug build) and
stopped an alias bomb, 100 000 nested brackets, 700 nested mappings, a self-reference, a
duplicate key and a second document, each within 50 ms. It gave the same answers with 0.5.0 and
0.4.1. With 0.4.1 it was also given 250 KB of nested sequences, explicit keys, flow mappings,
comments, tags and one long scalar (under 25 ms each) and 15 000 anchors (0.5 s in a debug build,
stopped by the node limit), so parsing runs outside the async threads.

### Limits

| What | Limit |
|---|---|
| Request | 1 MiB |
| Compose file | 256 KiB |
| Env files | 20, of 64 KiB each |
| Depth, nodes after aliases | 32, 20 000 |
| Text after aliases | 1 MiB: aliases of one long text cost few nodes but could copy gigabytes |
| Nested defaults | 8 |
| Text after interpolation, whole import | 512 KiB: `${A}` repeated could otherwise grow to gigabytes |
| Services | 50 |
| Findings returned | 200, then a count |

### What is created is what was previewed

The preview stores nothing. It returns a `digest`: HMAC-SHA256, with a random key of the
running process, over the canonical form of the whole plan, **including** secret values. A
plain hash would let someone who sees the response guess a weak password.

The import receives the same input and the digest, builds the plan again with the same code
and compares in constant time. A different file, choice or value, or a Control Plane that
restarted or was updated meanwhile, gives `409` "preview it again" and creates nothing.

The digest does not cover the outside world: a domain, project name or node can be taken or
lost in between. Preview and import run the same checks, so that is a `409` too. A tag such
as `latest` can point to another image, as in any deployment.

### API

`admin` for both, because creating a project needs it today. An operator could not repair
the result, and the file decides images, mounts and secrets.

| Method | Path | Answer |
|---|---|---|
| `POST` | `/compose/preview` | `200`, also with blockers; `400` only if the request itself is malformed or over a limit |
| `POST` | `/compose/import` | `201` with project, services and `deploy_order`; `400` with blockers; `409` as above |

```json
{
  "project": "shop",
  "node": null,
  "file": "services: …",
  "env": "DB_PASSWORD=…",
  "env_files": { "./web.env": "…" },
  "profiles": [],
  "services": {
    "web": { "domains": ["shop.example"], "port": 3000, "secrets": { "BANNER_KEY": false } },
    "db": { "probe_port": 5432 }
  },
  "empty_volumes": ["./media"],
  "host_paths": ["/srv/media"],
  "digest": "…"
}
```

`display_name` is optional. A choice about a service, variable or path that does not exist is
a blocker. The preview returns `digest` only without blockers.

### CLI

`zefir compose preview FILE` and `zefir compose import FILE PROJECT` with `--domain
web=shop.example`, `--port web=3000`, `--secret web/VAR`, `--plain web/VAR`,
`--empty-volume ./media`, `--allow-host-path /srv/media`, `--with-profile`, `--node`, `--follow`.
`import` shows the preview and asks; `--yes` skips the question, never a blocker.

`.env` and the named env files are read from the directory of the Compose file and listed.
A path that leaves it, also through a symlink, is not read: a downloaded file could name
`~/.aws/credentials`. `--env-file NAME=PATH` gives one explicitly.

### Dashboard

**Import Compose file** on the projects page, for administrators only:

1. Paste or upload the file and `.env`; a box appears for each env file it names.
2. Preview: blockers first, then one card per service (image, domains and port, variables
   with a secret switch, volumes, warnings) and the deployment order. Host paths have their
   own checkboxes. The text stays editable.
3. Any change disables **Create project** until the preview is updated.
4. The result reuses the catalog's deployment progress.

Findings travel as a code with parameters and an English text; the dashboard translates the
code. English and Spanish. File and values live only in the page's memory.

### Security

- The file is untrusted input from the internet. The importer opens no file, follows no URL
  and runs nothing; every image it names appears in the preview.
- A host path needs its own confirmation because `BindPolicy` protects the server, not
  personal data: it allows `/root/.ssh` or `/home`.
- The import can do nothing an administrator could not do service by service.

## Failures

- **While creating**: the project is deleted, as with templates. Nothing was deployed, so no
  container or volume exists. If that deletion fails too (a node that stops answering), the
  error names the project left behind.
- **Crash while creating**: a project with some undeployed services remains; delete it and
  import again. The same happens with templates today.
- **While deploying**: the chain stops. The project **stays**, with the failure on its page;
  fix the service and deploy the rest. Nothing is deleted, since databases may hold data. A
  Control Plane restart also stops the chain.
- **Lost answer**: repeating the import gives `409`, the project exists.

## Tests

- **Domain**: every row of the tables; every key of the specification's schema (a copy with its
  commit in the fixtures) has a decision, so an update fails the test; interpolation and env
  files against results recorded from `docker compose config`; secret tracking; names; inferred
  order, with WordPress and Gitea; volume names. Property tests: no panic on any text, and no
  finding contains a planted secret.
- **YAML**: the hostile inputs above; duplicate and merge keys; limits at the edge.
- **Real files**: about ten small files written for the tests after common patterns (web with
  database, cache and worker, shared volume, anchors, profiles, env files, Traefik labels,
  socket, one-shot job), with the expected preview recorded. Files of other projects are not
  copied.
- **API**: roles; a planted secret appears in no response, log, error or audit entry; digest
  with a changed file, choice and value; conflicts; rollback when the third service fails;
  templates unchanged after the extraction.
- **CLI and web**: env files outside the directory; secret switch; stale preview; both languages.
- **Docker** (`#[ignore]`, only `zefir-test-*` with `dev.zefir.test=true`): a file with
  PostgreSQL, an application and a shared volume, without `depends_on`, is previewed and imported
  through the API. The application reaches `db` by name with the sealed password, answers through
  the test Caddy on its domain, both services see the shared volume, and no host port is open.

## Documentation

New `docs/compose.md` (what is accepted, how to fix each blocker, secrets, volumes, examples);
`api.md`, `cli.md`, `dashboard.md`, `security.md`, `networking.md`, `architecture.md`,
`README.md`.

## Delivery

| Unit | Commit |
|---|---|
| 1 | `refactor(control): share project creation between features` (`app/stack.rs`, no change in behaviour) |
| 2 | `feat(domain): interpolate compose values and env files` (tree, env files, secret tracking) |
| 3 | `feat(domain): plan services from a compose file` (key tables, names, volumes, order, findings) |
| 4 | `feat(control): preview and import compose files` (YAML, limits, digest, routes, Docker test, `docs/compose.md`) |
| 5 | `feat(cli): import compose files` |
| 6 | `feat(web): import compose files from the dashboard` |

Each unit builds, passes the tests and carries its own tests and docs. Nothing reaches users
before unit 4.

## Decided by the owner

Both on 2026-12-28:

1. **Host paths** are allowed within `BindPolicy`, after confirming each exact path. Refusing
   them all would be safer against a copied file but would block media libraries.
2. **Coverage**: this version ships with about 4 of 10 published files accepted without editing
   the text. Configuration files, `entrypoint` and `user` go to a later plan, with real use in
   hand: they touch the protocol and old agents.

## Changed while implementing

- **Text after aliases** has its own limit (see [Limits](#limits)), and an anchor keeps its depth,
  so that chained aliases cannot go deeper than 32 levels either.
- **A variable the user marks as secret** makes the `.env` variables it was built from
  credentials everywhere in the file, not only in that variable.
- **A detected credential marked as plain** is not shown in the preview, and neither is a command
  that seems to hold one.
- **`conflicts`**: the preview also lists what is in the way outside of the file (the project
  exists, the node does not, a domain is taken) and then returns no digest. An import answers them
  with `409`. A request of the wrong form gets a fixed message, because serde's quote the value.
- **An empty volume is not offered** for a relative path that is mounted read-only, is the
  directory itself, looks like a file or goes under `/etc`: the program expects contents there.
- **Rollback**, for templates too: the project is only deleted if it is the one just created, and
  if that fails the answer is a `503` that names the project left behind.
- **`sh -c` for a secret in a command** works, tried with Docker. Without the image's entrypoint
  script Redis runs as `root` instead of `redis`, so the advice includes the script; an image whose
  entrypoint is the program itself gets `sh` as an argument, and has no such fix.
- **A database image that runs a client** gets no probe. The Docker test found it: its worker with
  the PostgreSQL image waited for port 5432 until the deployment failed.
- **`--with-profile`** in the CLI, where `--profile` already chooses the server. `--probe-port` and
  `--env-file` complete the flags.
- **The dashboard page is `/compose`**: under `/projects` it would hide a project of that name.

## Not verified

- No application of the sample was deployed. The importer itself accepts the same files the script
  of [How many real files would work](#how-many-real-files-would-work) did: 8 of the 26 as published
  and 11 with empty volumes.
- Behaviour of Compose 5.8, the first with `jobs`: only 5.1.3 was available, and it rejects them.
