# Deployments

Zefir deploys a new image of a service with **blue-green, zero-downtime
deployments**: the new release starts next to the live one, must pass readiness
probes, and only then receives traffic through an atomic proxy switch. A release
that never becomes ready never receives a single request.

## Sources

Each service gets its image from a **source**:

- **Image** (the default): an image built elsewhere (your CI) and pulled from
  a registry; deployments are triggered as described below.
- **GitHub repository**: Zefir builds the image on the server from the branch
  you pick, on every push (or "Deploy latest commit"), and deploys it through
  the same pipeline, pinned by its image id and never pulled. See
  [GitHub sources](github.md).

## Triggering a deployment

- **API**: `POST /api/v1/projects/{project}/services/{service}/deployments` with
  `{"image": "…"}` and a bearer token (see [API](api.md)).
- **Signed webhook** from CI: `POST /api/v1/hooks/deploy/{project}/{service}`,
  authenticated with an HMAC-SHA256 signature instead of a token (below).

Both return `202 Accepted` immediately with a **rollout**: one deployment on
every node the service's [placement](multi-server.md#placement) selects (the
local node in all-in-one mode), all of the same release. The deployments run in
the background, in parallel, each on its own node. Follow the whole rollout with
`GET /api/v1/rollouts/{id}` (`running`, then `succeeded`, `partial` or `failed`)
and each deployment with `GET /api/v1/deployments/{id}` and
`GET /api/v1/deployments/{id}/events`.

A node that is offline when the rollout is queued gets a deployment that fails
at once (`node offline`); the other nodes proceed, and the rollout ends
`partial` if any of them succeeds. A node that drops before its deploy command
could be sent fails the same way. The node catches up at its next deploy.

The API and webhook bodies may narrow the rollout to some of the placed nodes
with `"targets": {"nodes": [...], "tags": [...]}` (see
[API](api.md#deployments-and-releases)); targets never add a node the placement
does not select. A rollback accepts the same `targets`.

### CI: GitHub Actions

Create the service's signing secret once and store it in the repository's secrets
(for example `ZEFIR_WEBHOOK_SECRET`), together with the Control Plane URL
(`ZEFIR_URL`):

```bash
curl -s -X POST -H "Authorization: Bearer $ZEFIR_TOKEN" \
  https://zefir.example.com/api/v1/projects/shop/services/api/webhook-secret
# {"secret":"<64 hex chars>", ...}  (shown once; calling it again rotates it)
```

Then build, push and deploy:

```yaml
name: deploy
on:
  push:
    branches: [main]

permissions:
  contents: read
  packages: write

jobs:
  deploy:
    runs-on: ubuntu-latest
    steps:
      - uses: actions/checkout@v4

      - uses: docker/login-action@v3
        with:
          registry: ghcr.io
          username: ${{ github.actor }}
          password: ${{ secrets.GITHUB_TOKEN }}

      - id: build
        uses: docker/build-push-action@v6
        with:
          push: true
          tags: ghcr.io/${{ github.repository }}:sha-${{ github.sha }}

      - name: Deploy with Zefir
        env:
          ZEFIR_URL: ${{ secrets.ZEFIR_URL }}
          ZEFIR_WEBHOOK_SECRET: ${{ secrets.ZEFIR_WEBHOOK_SECRET }}
          # Deploy the exact digest that was just pushed.
          IMAGE: ghcr.io/${{ github.repository }}@${{ steps.build.outputs.digest }}
        run: |
          set -euo pipefail
          body=$(printf '{"image":"%s"}' "$IMAGE")
          ts=$(date +%s)
          sig=$(printf '%s.%s' "$ts" "$body" \
            | openssl dgst -sha256 -hmac "$ZEFIR_WEBHOOK_SECRET" \
            | sed 's/^.*= //')
          curl --fail-with-body -sS -X POST \
            -H "Content-Type: application/json" \
            -H "X-Zefir-Timestamp: $ts" \
            -H "X-Zefir-Signature: sha256=$sig" \
            --data "$body" \
            "$ZEFIR_URL/api/v1/hooks/deploy/shop/api"
```

Notes:

- The signature covers `"<timestamp>.<body>"` byte for byte: sign exactly the body
  you send (`--data "$body"`, no reformatting).
- The timestamp must be within 5 minutes of the server clock, and each signature is
  accepted only once, so a captured request cannot be replayed.
- `repository` names must be lowercase for GHCR; use a fixed image name if your
  repository has uppercase letters.
- A private image needs a [registry credential](#private-registries) in Zefir
  (`docker login` on the server is not enough: the agent pulls through the
  Docker Engine API, which does not read `~/.docker/config.json`).

## The state machine

Every deployment is a row in `deployments` that walks this state machine (pure code
in `zefir_domain::DeployMachine`). Each transition is persisted together with a
progress event (`deployment_events`) before the next step starts.

```mermaid
stateDiagram-v2
    [*] --> Queued
    Queued --> Pulling
    Pulling --> Migrating: migrate_cmd set
    Pulling --> StartingCandidate
    Migrating --> StartingCandidate
    StartingCandidate --> Probing
    Probing --> CuttingOver
    CuttingOver --> Draining
    Draining --> Succeeded
    Queued --> RollingBack
    Pulling --> RollingBack
    Migrating --> RollingBack
    StartingCandidate --> RollingBack
    Probing --> RollingBack
    CuttingOver --> RollingBack
    RollingBack --> Failed
    Succeeded --> [*]
    Failed --> [*]
```

| State | What the agent does |
|---|---|
| `queued` | The deployment holds the service's **deploy lock** on its node: at most one unfinished deployment per service and node (a partial unique index on `deployments (service_id, node_id)`). A rollout is refused as a whole with `409 Conflict` while one of its reachable nodes still runs a deployment of the service; the deployments of a rollout are recorded together or not at all. |
| `pulling` | Ensures the project (and edge) networks, pulls the image (`pull_policy`, default `always`) and records its registry digest (`repository@sha256:…`). A pull that fails for a transient reason (the daemon or registry unreachable, a 5xx, containerd failing to commit a blob) is tried up to 3 times, 1 s then 2 s apart; an unknown image or tag and a refused credential fail at once. An image built on the server from a [GitHub source](github.md) (`zefir-build/…`, pinned by its image id) is never pulled, whatever `pull_policy` says: it must be present on the node ("built image … is missing on this node" otherwise). |
| `migrating` | Only if the service has a `migrate_cmd`: runs it to completion in an ephemeral container of the **new image**, with the service's environment (including secrets) and networks. A non-zero exit code aborts the deployment. |
| `starting_candidate` | Starts the new release in a container named `zefir-<project>--<service>-<id>` (distinct from the live one), on the same networks. |
| `probing` | Requires `healthy_threshold` (default **3**) consecutive successful readiness checks, one per second, within `readiness_timeout` (default **120 s**). A candidate that exits fails immediately. |
| `cutting_over` | Atomically switches the Caddy route's upstream to the candidate (`PATCH /id/<route>/handle/0/upstreams`), then records the candidate as the live instance and the release as deployed. |
| `draining` | Waits `drain_delay` (default 2 s) for requests already proxied to the old container, then stops it gracefully (`SIGTERM`, `SIGKILL` after the service's `stop_grace`, default **20 s**) and removes it. |
| `succeeded` | The new release is live. Old images are pruned (see below). |
| `rolling_back` → `failed` | See [Automatic rollback](#automatic-rollback). The error is stored on the deployment. |

Deploying always runs the service: a stopped service is started by its next
deployment. A service stopped by Priority Shedding is never deployed until the node
recovers.

### Readiness

The readiness check is the service's probe:

- **HTTP**: `GET http://<container-ip>:<port><path>` must answer `2xx` or `3xx`
  (redirects are not followed) within the probe `timeout`.
- **TCP**: a connection to `<container-ip>:<port>` must be accepted.

The port is the probe's `port`, or the service's public port. A public service
without a probe gets a TCP probe on its public port; an internal service without a
probe only needs its container to keep running. The agent probes container
addresses directly from the host, so the candidate is checked before Caddy ever
sends it traffic.

## Secrets

Secrets are set through the API (`PUT …/secrets/{KEY}`), sealed with
XChaCha20-Poly1305 under the master key, and only decrypted by the agent while it
builds the environment of a candidate or migration container. A service lists the
keys it needs in `secrets`; a deployment is refused (`400`) while a referenced key
has no value. Changing a secret takes effect at the next deployment. See
[security](security.md).

## Private registries

Images in private registries (a private `ghcr.io` package, a self-hosted
registry) need a credential, stored in the Control Plane:

```bash
# Prompts for the password or token without echo:
zefir registries add ghcr.io --username <github-user>
# Or from standard input (CI, scripts):
printf '%s' "$GHCR_TOKEN" | zefir registries add ghcr.io --username <github-user> --password-stdin
zefir registries list
zefir registries remove ghcr.io
```

The same is available in the dashboard (Settings → Registries) and the API
(`/api/v1/registries`, `admin` scope).

- **One credential per registry host**, used by every project. The host is
  matched against the image reference: `ghcr.io/acme/api:1` uses `ghcr.io`,
  `registry.example.com:5000/app` uses `registry.example.com:5000`, and images
  without a registry host (`nginx`, `acme/api`) use `docker.io`
  (`index.docker.io` and `registry-1.docker.io` are the same).
- For `ghcr.io`, use a GitHub personal access token (classic) with the
  **`read:packages`** scope only; the username is the GitHub account that owns
  the token.
- The credential is sealed with the master key, never returned by the API, and
  handed to the node with each deployment of an image of that registry
  (deploys, webhooks, rollbacks, migrations): it is used for the pull and never
  stored on the node. See [security](security.md#registry-credentials).
- A change applies at the next deployment. A missing or wrong credential fails
  the deployment at `pulling` with Docker's `unauthorized` message; nothing else
  changes (the previous release keeps serving).
- Pull policy `if-missing` or `never` skips the pull, and the credential, when
  the image is already on the node.

## Volumes

A service's `volumes` (see [API](api.md#services)) are mounted into
its candidate **and** migration containers, so a migration reaches the data it
migrates:

- A **named volume** (`"source": "pgdata"`) is looked up by its literal Docker
  name on the node. When it does not exist, the agent creates it, labeled
  `dev.zefir.managed=true`; when it exists (created by Zefir, by Compose or by
  hand) it is used as-is, with its data. Two services naming the same volume on
  one node share it.
- A **bind mount** (`"source": "/srv/acme/uploads"`) mounts an existing host path.
  Docker does not create a missing one: the deployment fails at
  `starting_candidate`. The [bind-mount policy](security.md#volumes-and-bind-mounts)
  is checked by the Control Plane when the service is saved and again by the
  agent, on the resolved path, before the container is created.
- `read_only: true` mounts the source read-only.

Containers are only created by deployments, so adding, removing or changing a
volume takes effect at the **next deployment**: the running container keeps its
mounts until then. Zefir **never deletes a volume**, not when a volume is removed
from a service, a service is deleted, or an image is pruned; remove an unused
volume with `docker volume rm` yourself. Volumes are per node: a service placed
on several nodes gets a separate volume (or host path) on each, and its data is
not replicated or moved between nodes.

During a blue-green deployment the live and the candidate containers mount the
same volumes at the same time, until the old container is drained. A workload
that keeps exclusive state in a read-write volume (a database data directory, an
SQLite file written by both) must not run twice: give it the `stop-first`
[deploy strategy](#deploy-strategies).

## Deploy strategies

A service's `deploy_strategy` decides how a deployment hands over from the live
container:

| Strategy | Order | Downtime |
|---|---|---|
| `blue-green` (default) | start and probe the candidate next to the live container, switch the route, then drain and remove the old container | none |
| `stop-first` | stop the live container (its stop grace period applies), start and probe the candidate, switch the route, then remove the old container | from the stop until the candidate passes its probes (Caddy answers `502` meanwhile) |

`stop-first` is for exclusive state: a database's data directory must never be
mounted read-write by two containers at once. The [migration from Docker +
nginx](migration.md) gives it to imported databases. The pull and the
`migrate_cmd` still run before the live container stops, so the gap only covers
the container start and its readiness probes.

When a `stop-first` deployment fails before the cutover, the candidate is
removed and the stopped container is **started again**; the deployment ends
`failed` as usual. If the agent restarts in the middle, [crash
recovery](#crash-recovery) starts the live container again (unless the service
is meant to be stopped or is shed).

Set it with the service body's `deploy_strategy` (`zefir services show` prints
it as `Deploys`); absent in a `PUT`, the current strategy stays.

## Migrations

With `migrate_cmd` set (for example `["./api", "migrate"]`), every deployment runs
the command in an ephemeral container of the **new** image before the candidate
starts, with the same environment, secrets and networks as the service (so it can
reach the database on the project network). The live release keeps serving while
the migration runs, so migrations must be backwards compatible with it
(expand/contract). A non-zero exit code fails the deployment before any candidate
starts; the migration container is always removed.

A service `command` (an argument vector replacing the image's `CMD`) is used by
the service's containers (live and candidates) only; migration containers run
`migrate_cmd`. Both are plain configuration: secrets reach the process through
environment variables, which a `sh -c` command can expand at start.

## Automatic rollback

Any failure before the cutover completes (pull error, failed migration, candidate
crash, readiness timeout, proxy error during the switch) moves the deployment to
`rolling_back`:

1. the candidate and any migration container are removed;
2. if the cutover had started, the live-instance record and the Caddy route are
   pointed back at the previous container;
3. the deployment ends `failed`.

The previous container is **never touched** before the cutover succeeds, so it keeps
serving throughout. A release that failed is never marked deployed and is not a
rollback target.

### Output of a failed step

When a migration exits non-zero, or a candidate exits or is not ready in time,
the agent reads the **last 50 lines** of that container's stdout and stderr (at
most **8 KiB**, whole lines from the end; 5 s at most) **before** removing it, and
attaches them to the `rolling_back` event as `output`. The dashboard shows it
under the event in the deployment's timeline, `zefir deployments show <id>` and
`zefir deploy` print it, and the agent logs it at `warn`.

Every value of the service's **secrets** is replaced by `***` before the output is
stored, logged or sent to the Control Plane (longest values first; a value spread
over several lines is found too). Plain environment variables are configuration
and are not redacted. If the output cannot be read, the event simply has none:
reading it never changes the outcome of the deployment.

Agents from before this change never send `output`; the field is optional on the wire and
in the API, so mixed versions keep working.

## Manual rollback

Rolling back means **deploying a previous release again**. Each deployed release
records the digest its image resolved to, and a rollback deploys that digest, so it
runs exactly the bytes that ran before even if the tag moved. Rollback targets are
the last `K` deployed releases of the service (`K = 5` by default). A rollback is an
ordinary blue-green deployment (`triggered_by = rollback`): it is probed, cut over
and drained like any other, as a rollout on every node the service is placed on.
A release that went live on some nodes of a `partial` rollout is a rollback
target.

## Crash recovery

The live container of each service is recorded on the node (`service_instances` in
`agent.db`) at cutover, before the old container is drained. When the agent starts,
it recovers every unfinished deployment of its node before accepting new ones (in
all-in-one mode the Control Plane runs this for the local node at startup; a remote
agent recovers its own and reports the outcome through its outbox):

- every container of the service other than the live one (orphaned candidates and
  migration containers) is removed;
- if traffic had already been cut over to the new release, the deployment completes
  as `succeeded`;
- otherwise the route is pointed back at the live container and the deployment ends
  `failed` (`interrupted by an agent restart`).

While a deployment (or its recovery) runs, the agent's [route
keeper](networking.md#route-keeper) leaves the service's route alone; the
cutover writes the route under the same route write lock the keeper uses, so a
repair planned before the cutover is never applied after it.

## Image pruning

After each successful deployment the agent removes:

- images of this service's older releases that are not among the last `K` deployed
  releases of **any** service and not used by any live container;
- dangling (untagged) images labeled `dev.zefir.managed=true`.

Only image references Zefir itself recorded in a release are ever removed, never
with force: Docker refuses to delete an image a container (of any owner) still uses.
Unrelated images on the host are never touched.

## Zero downtime and HTTP versions

Switching an upstream is a Caddy configuration change. Caddy applies it gracefully,
and the end-to-end test (`cargo test -p zefir-agent -- --ignored`) hammers the route
with concurrent HTTP/2 clients during a v1 → v2 deployment and a failed deployment,
and asserts that every single request succeeds.

Caddy 2.11 does, however, reset a few **HTTP/1.1** connections that are in flight
while *any* configuration change is applied (this was measured with the same test
using HTTP/1.1 clients; it is unrelated to the deployment itself, since reloads that
keep the same backend show it too). Browsers and HTTP/2 clients are unaffected; for
HTTP/1.1-only API clients, retrying idempotent requests on connection resets is
recommended.
